(() => {
  'use strict';
  if (window.__bloraEditor && window.__bloraEditor.__version === 2) return;

  const state = {
    version: 2,
    targets: new Map(),
    targetSeq: 1,
    rules: new Map(),
    refs: new Map(),
    refSeq: 1,
    detached: new Map(),
    duplicates: new Map(),
    sheet: null,
    styleEl: null,
    shadowSheets: new Map(),
  };

  function norm(value) {
    return String(value || '').replace(/\s+/g, ' ').trim();
  }

  function escapeCss(value) {
    if (window.CSS && typeof window.CSS.escape === 'function') return window.CSS.escape(value);
    return String(value).replace(/[^a-zA-Z0-9_-]/g, ch => `\\${ch}`);
  }

  function rectOf(el) {
    const r = el.getBoundingClientRect();
    return { x: r.x, y: r.y, width: r.width, height: r.height, top: r.top, left: r.left, right: r.right, bottom: r.bottom };
  }

  function isVisible(el) {
    const r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) return false;
    const style = getComputedStyle(el);
    return style.visibility !== 'hidden' && style.display !== 'none' && Number(style.opacity) !== 0;
  }

  function textOf(el) {
    if (!el) return '';
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) return el.value || '';
    return norm(el.innerText || el.textContent || '').slice(0, 160);
  }

  function attrMap(el) {
    const out = {};
    for (const attr of Array.from(el.attributes || [])) {
      if (attr.name === 'data-blora-target') continue;
      out[attr.name] = String(attr.value).slice(0, 240);
    }
    return out;
  }

  function selectorCandidates(el) {
    const list = [];
    const tag = el.tagName.toLowerCase();
    if (el.id) list.push(`#${escapeCss(el.id)}`);
    for (const name of ['data-testid', 'data-test', 'data-test-id', 'data-qa']) {
      const value = el.getAttribute(name);
      if (value) list.push(`${tag}[${name}="${escapeCss(value)}"]`);
    }
    const name = el.getAttribute('name');
    if (name) list.push(`${tag}[name="${escapeCss(name)}"]`);
    const aria = el.getAttribute('aria-label');
    if (aria) list.push(`${tag}[aria-label="${escapeCss(aria)}"]`);
    const href = el.getAttribute('href');
    if (href && el.tagName === 'A') list.push(`a[href="${escapeCss(href)}"]`);
    const alt = el.getAttribute('alt');
    if (alt && el.tagName === 'IMG') list.push(`img[alt="${escapeCss(alt)}"]`);
    const role = el.getAttribute('role');
    if (role) list.push(`${tag}[role="${escapeCss(role)}"]`);
    const type = el.getAttribute('type');
    if (type && (el.tagName === 'INPUT' || el.tagName === 'BUTTON')) list.push(`${tag}[type="${escapeCss(type)}"]`);
    for (const attr of Array.from(el.attributes || [])) {
      if (!attr.name.startsWith('data-') || attr.name === 'data-blora-target') continue;
      if (['data-testid', 'data-test', 'data-test-id', 'data-qa'].includes(attr.name)) continue;
      list.push(`${tag}[${attr.name}="${escapeCss(attr.value)}"]`);
      break;
    }
    if (el.classList && el.classList.length) {
      const classes = Array.from(el.classList).filter(c => c && !c.startsWith('blora')).slice(0, 2);
      if (classes.length) list.push(`${tag}.${classes.map(escapeCss).join('.')}`);
    }
    return list;
  }

  function allRoots() {
    const roots = [document];
    const queue = [document];
    let guard = 0;
    while (queue.length && guard < 100) {
      guard += 1;
      const root = queue.shift();
      let nodes = [];
      try { nodes = Array.from(root.querySelectorAll('*')); } catch (_) {}
      for (const node of nodes) {
        if (node.shadowRoot && !roots.includes(node.shadowRoot)) {
          roots.push(node.shadowRoot);
          queue.push(node.shadowRoot);
        }
      }
    }
    return roots;
  }

  function queryAll(selector) {
    const out = [];
    for (const root of allRoots()) {
      try { out.push(...Array.from(root.querySelectorAll(selector))); } catch (_) {}
    }
    return out;
  }

  function pathOf(el) {
    const parts = [];
    let node = el;
    while (node && node.nodeType === 1 && node !== document.documentElement) {
      const tag = node.tagName.toLowerCase();
      if (node === document.body) {
        parts.unshift('body');
        break;
      }
      let index = 1;
      let sibling = node.previousElementSibling;
      while (sibling) {
        if (sibling.tagName === node.tagName) index += 1;
        sibling = sibling.previousElementSibling;
      }
      parts.unshift(`${tag}:nth-of-type(${index})`);
      node = node.parentElement;
    }
    return parts.join(' > ');
  }

  function locatorOf(el) {
    return {
      selectors: selectorCandidates(el),
      tag: el.tagName.toLowerCase(),
      text: textOf(el).slice(0, 80),
      attrs: {
        id: el.id || null,
        name: el.getAttribute('name') || null,
        type: el.getAttribute('type') || null,
        role: el.getAttribute('role') || null,
        ariaLabel: el.getAttribute('aria-label') || null,
        dataTestId: el.getAttribute('data-testid') || null,
      },
      path: pathOf(el),
    };
  }

  function selectorScore(selector) {
    if (selector.startsWith('#')) return 10;
    if (selector.includes('[data-')) return 8;
    if (selector.includes('[name=') || selector.includes('[aria-label=')) return 6;
    if (selector.includes('[href=') || selector.includes('[alt=')) return 5;
    if (selector.includes('[role=') || selector.includes('[type=')) return 4;
    return 3;
  }

  function scoreNode(node, selector, locator) {
    let score = selectorScore(selector);
    if (locator.tag && node.tagName.toLowerCase() === locator.tag) score += 2;
    const wanted = norm(locator.text);
    if (wanted && textOf(node).includes(wanted.slice(0, 40))) score += 4;
    if (locator.path && pathOf(node) === locator.path) score += 4;
    return score;
  }

  function resolve(locator) {
    if (!locator) return null;
    const selectors = Array.isArray(locator.selectors) ? locator.selectors : [];
    let best = null;
    let bestScore = -1;
    for (const selector of selectors) {
      try {
        const nodes = queryAll(selector);
        for (const node of nodes) {
          const score = scoreNode(node, selector, locator);
          if (score > bestScore) {
            best = node;
            bestScore = score;
          }
        }
      } catch (_) {
        // Ignore invalid selectors from stale or hostile descriptors.
      }
    }
    if (best) return best;
    if (locator.path) {
      for (const root of allRoots()) {
        try {
          const node = root.querySelector(locator.path);
          if (node) return node;
        } catch (_) {}
      }
    }
    return null;
  }

  function targetFor(el) {
    for (const [id, node] of state.targets) {
      if (node === el) return id;
    }
    const id = `v${state.targetSeq++}`;
    state.targets.set(id, el);
    el.setAttribute('data-blora-target', id);
    return id;
  }

  function targetElement(locator) {
    return resolve(locator);
  }

  function ensureSheet() {
    if (state.sheet) return;
    try {
      if (Array.isArray(document.adoptedStyleSheets)) {
        const sheet = new CSSStyleSheet();
        document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
        state.sheet = sheet;
        return;
      }
    } catch (_) {
      state.sheet = null;
    }
    if (!state.styleEl) {
      state.styleEl = document.createElement('style');
      state.styleEl.setAttribute('data-blora-editor-style', '1');
      (document.head || document.documentElement).appendChild(state.styleEl);
    }
  }

  function syncSheet() {
    const blocks = [];
    for (const [id, rules] of state.rules) {
      const declarations = [];
      for (const [prop, value] of Object.entries(rules)) {
        declarations.push(`${prop}: ${value} !important;`);
      }
      if (declarations.length) blocks.push(`[data-blora-target="${id}"] { ${declarations.join(' ')} }`);
    }
    const css = blocks.join('\n');
    ensureSheet();
    if (state.sheet) {
      try { state.sheet.replaceSync(css); } catch (_) {}
    } else if (state.styleEl) {
      state.styleEl.textContent = css;
    }
    for (const root of allRoots()) {
      if (root === document) continue;
      try {
        let sheet = state.shadowSheets.get(root);
        if (!sheet && Array.isArray(root.adoptedStyleSheets)) {
          sheet = new CSSStyleSheet();
          root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
          state.shadowSheets.set(root, sheet);
        }
        if (sheet) {
          sheet.replaceSync(css);
        } else {
          let style = root.querySelector('style[data-blora-editor-style]');
          if (!style) {
            style = document.createElement('style');
            style.setAttribute('data-blora-editor-style', '1');
            root.appendChild(style);
          }
          style.textContent = css;
        }
      } catch (_) {}
    }
  }

  function safeProperty(prop) {
    const value = String(prop || '').trim();
    if (!/^[a-zA-Z][a-zA-Z0-9-]*$/.test(value)) throw new Error('invalid style property');
    return value.toLowerCase();
  }

  function safeValue(value) {
    const text = String(value == null ? '' : value).trim();
    if (/[;{}]/.test(text) || text.length > 400) throw new Error('invalid style value');
    return text;
  }

  function setRule(id, prop, value) {
    const rules = state.rules.get(id) || {};
    if (value === '' || value == null) delete rules[prop];
    else rules[prop] = value;
    state.rules.set(id, rules);
    syncSheet();
  }

  function ruleValue(id, prop) {
    const rules = state.rules.get(id) || {};
    return rules[prop] ?? null;
  }

  function parseTranslate(value) {
    if (!value || value === 'none') return [0, 0];
    const parts = String(value).trim().split(/\s+/);
    const x = parseFloat(parts[0]) || 0;
    const y = parseFloat(parts[1] ?? parts[0]) || 0;
    return [x, y];
  }

  function computed(el, prop) {
    try {
      const value = getComputedStyle(el).getPropertyValue(prop);
      return value ? value.trim() : '';
    } catch (_) {
      return '';
    }
  }

  function describe(el) {
    if (!el) return null;
    const id = targetFor(el);
    const style = getComputedStyle(el);
    const attributes = attrMap(el);
    const result = {
      eid: id,
      tag: el.tagName.toLowerCase(),
      id: el.id || '',
      classes: Array.from(el.classList || []),
      role: el.getAttribute('role') || '',
      name: el.getAttribute('aria-label') || el.getAttribute('title') || '',
      text: textOf(el),
      rect: rectOf(el),
      locator: locatorOf(el),
      editable: el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el.isContentEditable,
      inputType: el instanceof HTMLInputElement ? el.type : '',
      attributes,
      computed: {
        display: style.display,
        position: style.position,
        width: style.width,
        height: style.height,
        color: style.color,
        backgroundColor: style.backgroundColor,
        fontSize: style.fontSize,
        fontWeight: style.fontWeight,
        lineHeight: style.lineHeight,
        textAlign: style.textAlign,
        marginTop: style.marginTop,
        marginRight: style.marginRight,
        marginBottom: style.marginBottom,
        marginLeft: style.marginLeft,
        paddingTop: style.paddingTop,
        paddingRight: style.paddingRight,
        paddingBottom: style.paddingBottom,
        paddingLeft: style.paddingLeft,
        gap: style.gap,
        borderRadius: style.borderRadius,
        border: style.border,
        boxShadow: style.boxShadow,
        opacity: style.opacity,
        translate: style.translate,
        transform: style.transform,
        zIndex: style.zIndex,
      },
    };
    try {
      const before = getComputedStyle(el, '::before').content;
      const after = getComputedStyle(el, '::after').content;
      result.pseudo = {
        before: before && before !== 'none' && before !== 'normal' ? before : null,
        after: after && after !== 'none' && after !== 'normal' ? after : null,
      };
    } catch (_) {
      result.pseudo = { before: null, after: null };
    }
    return result;
  }

  function deepElementFromPoint(root, x, y) {
    let el = root.elementFromPoint ? root.elementFromPoint(x, y) : null;
    while (el && el.shadowRoot) {
      const inner = el.shadowRoot.elementFromPoint ? el.shadowRoot.elementFromPoint(x, y) : null;
      if (!inner || inner === el) break;
      el = inner;
    }
    return el;
  }

  function probe(x, y) {
    const el = deepElementFromPoint(document, Number(x), Number(y));
    if (!el) return null;
    if (el === document.documentElement) return null;
    return describe(el);
  }

  function active() {
    let el = document.activeElement;
    while (el && el.shadowRoot && el.shadowRoot.activeElement) el = el.shadowRoot.activeElement;
    if (!el || el === document.body) return null;
    return describe(el);
  }

  function scopeMatches(data) {
    if (!data || !data.scope || data.scope === 'all') return true;
    const width = window.innerWidth;
    if (data.scope === 'current') {
      return !data.viewport_width || Math.abs(width - Number(data.viewport_width)) <= 2;
    }
    if (data.scope === 'max') return width <= Number(data.max_width || 768);
    if (data.scope === 'min') return width >= Number(data.min_width || 1024);
    if (data.scope === 'range') {
      return width >= Number(data.min_width || 768) && width <= Number(data.max_width || 1024);
    }
    return true;
  }

  function apply(op) {
    if (!op || !op.kind) return { ok: false, error: 'missing op' };
    const el = targetElement(op.target);
    if (!el) return { ok: false, error: 'stale', stale: true };
    const id = targetFor(el);
    const data = op.data || {};
    if (!scopeMatches(data)) {
      try {
        if (op.kind === 'style.set' || op.kind === 'style.remove') {
          setRule(id, safeProperty(data.property), '');
        } else if (op.kind === 'element.move' || op.kind === 'element.resize') {
          for (const prop of ['translate', 'width', 'height']) setRule(id, prop, '');
        }
      } catch (_) {}
      return { ok: true, skipped: true, eid: id };
    }
    try {
      if (op.kind === 'style.set' || op.kind === 'style.remove') {
        const prop = safeProperty(data.property);
        const before = ruleValue(id, prop) ?? computed(el, prop);
        if (op.kind === 'style.remove') {
          setRule(id, prop, '');
          return { ok: true, before, after: null, eid: id };
        }
        const value = safeValue(data.value);
        setRule(id, prop, value);
        return { ok: true, before, after: value, eid: id };
      }
      if (op.kind === 'element.move') {
        const dx = Number(data.dx) || 0;
        const dy = Number(data.dy) || 0;
        const current = computed(el, 'translate');
        const [bx, by] = parseTranslate(current);
        const before = { translate: current };
        const after = { translate: `${bx + dx}px ${by + dy}px` };
        setRule(id, 'translate', after.translate);
        return { ok: true, before, after, eid: id };
      }
      if (op.kind === 'element.resize') {
        const before = { width: computed(el, 'width'), height: computed(el, 'height'), translate: computed(el, 'translate') };
        const after = {};
        if (data.width != null) {
          const width = Math.max(1, Number(data.width) || 1);
          setRule(id, 'width', `${width}px`);
          after.width = `${width}px`;
        }
        if (data.height != null) {
          const height = Math.max(1, Number(data.height) || 1);
          setRule(id, 'height', `${height}px`);
          after.height = `${height}px`;
        }
        if (data.translateX != null || data.translateY != null) {
          const tx = Number(data.translateX) || 0;
          const ty = Number(data.translateY) || 0;
          setRule(id, 'translate', `${tx}px ${ty}px`);
          after.translate = `${tx}px ${ty}px`;
        }
        return { ok: true, before, after, eid: id };
      }
      if (op.kind === 'text.set') {
        const value = String(data.text == null ? '' : data.text);
        if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
          const before = el.value;
          const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
          const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
          if (setter) setter.call(el, value);
          else el.value = value;
          el.dispatchEvent(new Event('input', { bubbles: true }));
          el.dispatchEvent(new Event('change', { bubbles: true }));
          return { ok: true, before, after: value, eid: id };
        }
        const before = el.textContent || '';
        el.textContent = value;
        return { ok: true, before, after: value, eid: id };
      }
      if (op.kind === 'attr.set' || op.kind === 'attr.remove') {
        const name = String(data.name || '');
        if (!/^[a-zA-Z_:][a-zA-Z0-9_.:-]*$/.test(name) || name.startsWith('data-blora')) throw new Error('invalid attribute');
        const before = el.getAttribute(name);
        if (op.kind === 'attr.remove') el.removeAttribute(name);
        else el.setAttribute(name, String(data.value == null ? '' : data.value));
        return { ok: true, before, after: el.getAttribute(name), eid: id };
      }
      if (op.kind === 'class.toggle') {
        const name = String(data.name || '');
        if (!name) throw new Error('missing class');
        const had = el.classList.contains(name);
        el.classList.toggle(name, data.on == null ? !had : !!data.on);
        return { ok: true, before: had, after: el.classList.contains(name), eid: id };
      }
      if (op.kind === 'element.delete') {
        const parent = el.parentNode;
        if (!parent) return { ok: false, error: 'stale' };
        state.detached.set(op.id || `del_${Date.now()}`, { node: el, parent, next: el.nextSibling });
        parent.removeChild(el);
        return { ok: true, before: 'attached', after: 'detached', eid: id };
      }
      if (op.kind === 'element.duplicate') {
        const clone = el.cloneNode(true);
        clone.removeAttribute('data-blora-target');
        if (el.parentNode) el.parentNode.insertBefore(clone, el.nextSibling);
        state.duplicates.set(op.id || `dup_${Date.now()}`, clone);
        return { ok: true, before: null, after: locatorOf(clone), eid: targetFor(clone) };
      }
      if (op.kind === 'element.reorder') {
        const parent = el.parentNode;
        if (!parent) return { ok: false, error: 'stale' };
        const before = { parent: locatorOf(parent), previous: el.previousElementSibling ? locatorOf(el.previousElementSibling) : null };
        if (data.direction === 'up') {
          const previous = el.previousElementSibling;
          if (!previous) return { ok: true, before, after: before, noop: true, eid: id };
          parent.insertBefore(el, previous);
        } else if (data.direction === 'down') {
          const next = el.nextElementSibling;
          if (!next) return { ok: true, before, after: before, noop: true, eid: id };
          parent.insertBefore(el, next.nextSibling);
        } else {
          const reference = resolve(data.before || data.after || null);
          if (!reference || !reference.parentNode) return { ok: false, error: 'stale' };
          if (data.after) reference.parentNode.insertBefore(el, reference.nextSibling);
          else reference.parentNode.insertBefore(el, reference);
        }
        return { ok: true, before, after: locatorOf(el), eid: id };
      }
      if (op.kind === 'html.set') {
        const before = el.outerHTML;
        el.outerHTML = String(data.html == null ? '' : data.html);
        return { ok: true, before, after: String(data.html || ''), eid: id };
      }
      return { ok: false, error: `unknown op: ${op.kind}` };
    } catch (error) {
      return { ok: false, error: String(error && error.message || error) };
    }
  }

  function revert(op) {
    if (!op || !op.kind) return { ok: false, error: 'missing op' };
    const data = op.data || {};
    const before = op.before || {};
    const el = targetElement(op.target);
    try {
      if (op.kind === 'style.set' || op.kind === 'style.remove') {
        if (!el) return { ok: false, error: 'stale' };
        const id = targetFor(el);
        const prop = safeProperty(data.property);
        const value = before && typeof before === 'object' && 'value' in before ? before.value : before;
        setRule(id, prop, value == null ? '' : safeValue(value));
        return { ok: true, eid: id };
      }
      if (op.kind === 'element.move' || op.kind === 'element.resize') {
        if (!el) return { ok: false, error: 'stale' };
        const id = targetFor(el);
        const source = before && typeof before === 'object' ? before : {};
        for (const prop of ['translate', 'width', 'height']) {
          if (source[prop] != null) {
            const raw = String(source[prop]);
            const value = prop === 'translate' ? raw : raw;
            setRule(id, prop, value === 'none' || value === 'auto' ? '' : safeValue(value));
          }
        }
        return { ok: true, eid: id };
      }
      if (op.kind === 'text.set') {
        if (!el) return { ok: false, error: 'stale' };
        const value = typeof before === 'string' ? before : (before.text ?? '');
        if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
          el.value = String(value);
          el.dispatchEvent(new Event('input', { bubbles: true }));
          el.dispatchEvent(new Event('change', { bubbles: true }));
        } else {
          el.textContent = String(value);
        }
        return { ok: true, eid: targetFor(el) };
      }
      if (op.kind === 'attr.set' || op.kind === 'attr.remove') {
        if (!el) return { ok: false, error: 'stale' };
        const name = String(data.name || '');
        if (before == null) el.removeAttribute(name);
        else el.setAttribute(name, String(before));
        return { ok: true, eid: targetFor(el) };
      }
      if (op.kind === 'class.toggle') {
        if (!el) return { ok: false, error: 'stale' };
        el.classList.toggle(String(data.name), !!before);
        return { ok: true, eid: targetFor(el) };
      }
      if (op.kind === 'element.delete') {
        const saved = state.detached.get(op.id || '');
        if (!saved || !saved.parent) return { ok: false, error: 'stale' };
        saved.parent.insertBefore(saved.node, saved.next && saved.next.parentNode === saved.parent ? saved.next : null);
        state.detached.delete(op.id || '');
        return { ok: true, eid: targetFor(saved.node) };
      }
      if (op.kind === 'element.duplicate') {
        const clone = state.duplicates.get(op.id || '');
        if (clone && clone.parentNode) clone.parentNode.removeChild(clone);
        state.duplicates.delete(op.id || '');
        return { ok: true };
      }
      if (op.kind === 'element.reorder') {
        if (!el || !el.parentNode) return { ok: false, error: 'stale' };
        if (data.direction === 'up') {
          const next = el.nextElementSibling;
          if (next) el.parentNode.insertBefore(el, next.nextSibling);
        } else if (data.direction === 'down') {
          const previous = el.previousElementSibling;
          if (previous) el.parentNode.insertBefore(el, previous);
        }
        return { ok: true, eid: targetFor(el) };
      }
      if (op.kind === 'html.set') {
        if (!el) return { ok: false, error: 'stale' };
        el.outerHTML = String(typeof before === 'string' ? before : before.html || '');
        return { ok: true };
      }
      return { ok: false, error: 'unsupported revert' };
    } catch (error) {
      return { ok: false, error: String(error && error.message || error) };
    }
  }

  function clear(op) {
    if (!op || !op.kind) return { ok: false, error: 'missing op' };
    const el = targetElement(op.target);
    if (!el) return { ok: true, stale: true };
    const id = targetFor(el);
    const data = op.data || {};
    try {
      if (op.kind === 'style.set' || op.kind === 'style.remove') {
        setRule(id, safeProperty(data.property), '');
      } else if (op.kind === 'element.move' || op.kind === 'element.resize') {
        for (const prop of ['translate', 'width', 'height']) setRule(id, prop, '');
      }
      return { ok: true };
    } catch (error) {
      return { ok: false, error: String(error && error.message || error) };
    }
  }

  function normalizedStyle(prop, value) {
    try {
      const probe = document.createElement('div');
      probe.style.cssText = 'position:absolute;visibility:hidden;pointer-events:none;';
      probe.style.setProperty(prop, value);
      (document.body || document.documentElement).appendChild(probe);
      const computedValue = getComputedStyle(probe).getPropertyValue(prop).trim();
      probe.remove();
      return computedValue;
    } catch (_) {
      return String(value || '').trim();
    }
  }

  function baseMatches(op, el) {
    const data = op.data || {};
    try {
      if (op.kind === 'style.set') {
        const prop = safeProperty(data.property);
        const target = normalizedStyle(prop, safeValue(data.value));
        return target !== '' && computed(el, prop) === target;
      }
      if (op.kind === 'text.set') {
        const wanted = String(data.text == null ? '' : data.text);
        if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) return el.value === wanted;
        return (el.textContent || '') === wanted;
      }
      if (op.kind === 'attr.set') return el.getAttribute(String(data.name || '')) === String(data.value == null ? '' : data.value);
      if (op.kind === 'attr.remove') return !el.hasAttribute(String(data.name || ''));
      return false;
    } catch (_) {
      return false;
    }
  }

  function hydrate(ops) {
    const results = [];
    const previous = state.rules;
    state.rules = new Map();
    syncSheet();
    for (const op of Array.isArray(ops) ? ops : []) {
      if (['applied', 'rejected', 'reverted'].includes(op.status)) continue;
      const el = targetElement(op.target);
      if (!el) {
        results.push({ id: op.id, ok: false, error: 'stale', stale: true });
        continue;
      }
      const opData = op.data || {};
      if (!scopeMatches(opData)) {
        results.push({ id: op.id, ok: true, skipped: true });
        continue;
      }
      if (baseMatches(op, el)) {
        results.push({ id: op.id, ok: true, reconciled: true });
        continue;
      }
      const result = apply(op);
      results.push({ id: op.id, ok: !!result.ok, error: result.error || null, stale: !!result.stale });
    }
    if (results.every(result => !result.ok && !result.reconciled)) {
      state.rules = previous;
      syncSheet();
    }
    return results;
  }

  function roleOf(el) {
    const explicit = el.getAttribute('role');
    if (explicit) return explicit;
    const tag = el.tagName.toLowerCase();
    if (tag === 'a') return 'link';
    if (tag === 'button') return 'button';
    if (tag === 'input') {
      const type = (el.getAttribute('type') || 'text').toLowerCase();
      if (['button', 'submit', 'reset'].includes(type)) return 'button';
      if (type === 'checkbox') return 'checkbox';
      if (type === 'radio') return 'radio';
      return 'textbox';
    }
    if (tag === 'textarea') return 'textbox';
    if (tag === 'select') return 'combobox';
    if (/^h[1-6]$/.test(tag)) return 'heading';
    if (tag === 'img') return 'img';
    if (tag === 'nav') return 'navigation';
    if (tag === 'main') return 'main';
    if (tag === 'header') return 'banner';
    if (tag === 'footer') return 'contentinfo';
    if (tag === 'form') return 'form';
    return '';
  }

  function nameOf(el) {
    const aria = el.getAttribute('aria-label');
    if (aria) return norm(aria).slice(0, 120);
    if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
      if (el.labels && el.labels.length) return norm(el.labels[0].innerText).slice(0, 120);
      return norm(el.getAttribute('placeholder') || el.getAttribute('name') || '').slice(0, 120);
    }
    if (el.tagName === 'IMG') return norm(el.getAttribute('alt') || '').slice(0, 120);
    return norm(el.innerText || el.textContent || '').slice(0, 120);
  }

  function snapshot() {
    state.refs.clear();
    state.refSeq = 1;
    const selector = 'a,button,input,textarea,select,summary,[role],[contenteditable="true"],h1,h2,h3,h4,h5,h6,img[alt],nav,main,header,footer,form';
    const nodes = queryAll(selector).slice(0, 500);
    const items = [];
    for (const el of nodes) {
      if (!isVisible(el)) continue;
      const role = roleOf(el);
      if (!role) continue;
      const ref = `e${state.refSeq++}`;
      state.refs.set(ref, el);
      const item = {
        ref,
        role,
        name: nameOf(el),
        rect: rectOf(el),
        disabled: !!el.disabled,
      };
      if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
        const type = (el.getAttribute('type') || '').toLowerCase();
        item.value = type === 'password' ? '[redacted]' : String(el.value || '').slice(0, 120);
        if (type) item.inputType = type;
        if (el.checked != null) item.checked = !!el.checked;
      }
      if (el.tagName === 'A' && el.href) item.href = el.href;
      items.push(item);
    }
    return { title: document.title, url: location.href, items, text: norm(document.body?.innerText || '').slice(0, 4000) };
  }

  function resolveRef(ref) {
    const el = state.refs.get(String(ref));
    if (!el || !el.isConnected) return null;
    try { el.scrollIntoView({ block: 'center', inline: 'center' }); } catch (_) {}
    return { rect: rectOf(el), descriptor: describe(el) };
  }

  function getRect(locator) {
    const el = targetElement(locator);
    if (!el) return null;
    try { el.scrollIntoView({ block: 'center', inline: 'center' }); } catch (_) {}
    return { rect: rectOf(el), descriptor: describe(el) };
  }

  const observer = new MutationObserver(() => {
    for (const [id, node] of state.targets) {
      if (node && node.isConnected && node.getAttribute('data-blora-target') !== id) {
        try { node.setAttribute('data-blora-target', id); } catch (_) {}
      }
    }
  });
  try {
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-blora-target'], childList: true, subtree: true });
  } catch (_) {}

  window.__bloraEditor = {
    __version: 2,
    probe,
    describe,
    active,
    apply,
    revert,
    clear,
    hydrate,
    snapshot,
    resolveRef,
    getRect,
    locatorOf,
  };
})();
