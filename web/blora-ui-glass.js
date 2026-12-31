/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (C) 2026 Blora Agent contributors
 *
 * Liquid Glass optics for Intelligent UI blocks.
 *
 * Reuses the console's liquid material engine without taking over the chat
 * page's wallpaper, hue or global motion preferences:
 *   - `window.CrewRouterLiquidOptics` (web/liquid-optics.js) builds the
 *     SVG edge-refraction filters (`feDisplacementMap` bevel maps) for glass
 *     panels, floating menus, and the rim of the selection droplet.
 *   - `window.CrewRouterLiquidSwitch` (web/liquid-switch.js) mounts the
 *     pressed-switch glass thumb lens for `.blora-switch` tracks inside
 *     `.lg-scope` (every Intelligent UI root carries `lg-scope`).
 *
 * Structure vs optics: the renderer owns the DOM (including the droplet
 * capsule `.bui-droplet` and its optical rim `.bui-droplet-rim` inside
 * `.bui-segmented`); this module only positions the droplet over the selected
 * item and keeps `--lens` filters attached.
 */
(function (global) {
  'use strict';

  const NS = 'http://www.w3.org/2000/svg';
  const PANEL_SELECTOR = '.bui-glass';
  const CAPSULE_SELECTOR = '.bui-glass-capsule';
  const MENU_SELECTOR = '.bui-popover__panel, .blora-select__popup, .blora-dropdown__menu';
  const SEGMENT_SELECTOR = '.bui-segmented';
  const ITEM_SELECTOR = '.bui-segment';

  const state = {
    started: false,
    scheduled: false,
    pendingRoot: null,
    serial: 0,
    defs: null,
    lenses: new Map(),      // element -> { filter, key, profile, box, el, url }
    byBox: new Map(),       // box element -> Set of lens elements sharing it
    observed: new Set(),    // ResizeObserver targets currently observed
    pendingRoots: [],
    boxes: new Set(),       // segmented boxes tracked for resize
    scope: null,
    ro: null,
    mo: null,
  };

  function rootEl() { return document.documentElement; }

  // The liquid material needs the BloraDesign wallpaper bands behind it to
  // refract; index.html ships #lg-wallpaper statically, create it if absent.
  // Purely local to the chat page: never touches theme/palette/motion settings.
  function ensureWallpaper() {
    if (!document.body || document.getElementById('lg-wallpaper')) return;
    if (!document.querySelector || !document.querySelector('.lg-page')) return;
    const host = document.createElement('div');
    host.id = 'lg-wallpaper';
    host.className = 'lg-wallpaper';
    host.setAttribute('data-mode', 'theme');
    host.setAttribute('aria-hidden', 'true');
    const stops = ['--wp-bg', '--wp-1', '--wp-2', '--wp-3', '--wp-4', '--wp-5', '--wp-6'];
    const paths = [
      '<rect width="1800" height="1200" fill="var(--wp-bg)"/>',
      '<path d="M-180-100H1120C997 91 844 230 613 332L-180 686Z" fill="var(--wp-1)"/>',
      '<path d="M-160 1200V884L514 545C835 384 1021 191 1120-100H1287C1207 255 1008 475 666 664L-160 1121Z" fill="var(--wp-2)"/>',
      '<path d="M-160 1200V1121L666 664C998 480 1203 260 1287-100H1370C1310 272 1112 537 765 743L-20 1200Z" fill="var(--wp-3)"/>',
      '<path d="M-160 1200H-20L765 743C1061 567 1246 347 1332 68C1283 398 1080 666 790 850L237 1200Z" fill="var(--wp-4)"/>',
      '<path d="M237 1200 790 850C983 727 1138 566 1236 374C1170 601 1012 792 817 926L419 1200Z" fill="var(--wp-5)"/>',
      '<path d="M1800 1200H885C1027 1098 1168 992 1311 909C1477 813 1644 774 1800 779Z" fill="var(--wp-6)"/>',
    ];
    host.innerHTML = '<svg viewBox="0 0 1800 1200" preserveAspectRatio="xMidYMid slice" aria-hidden="true">' + paths.join('') + '</svg>';
    document.body.insertBefore ? document.body.insertBefore(host, document.body.firstChild || null) : document.body.appendChild(host);
  }
  function motionReduced() { return rootEl().getAttribute('data-reduce-motion') === 'true'; }

  function supported() {
    const ua = global.navigator ? navigator.userAgent : '';
    return /(Chrome|Chromium|Edg)\/\d/.test(ua)
      && !/(Firefox|CriOS|EdgiOS)\//.test(ua)
      && typeof CSS !== 'undefined' && typeof CSS.supports === 'function'
      && CSS.supports('backdrop-filter', 'url(#probe)');
  }

  function hasOptics() {
    return !!(global.CrewRouterLiquidOptics && document.createElementNS);
  }

  function createScope() {
    const cleanups = [];
    return {
      signal: { aborted: false },
      listen(target, type, fn, options) {
        if (!target) return;
        target.addEventListener(type, fn, options);
        cleanups.push(() => target.removeEventListener(type, fn, options));
      },
      later(fn, delay) {
        const id = setTimeout(fn, delay);
        cleanups.push(() => clearTimeout(id));
        return id;
      },
      cleanup(fn) { cleanups.push(fn); },
      dispose() {
        this.signal.aborted = true;
        for (const fn of cleanups.splice(0)) { try { fn(); } catch (_) { /* ignore */ } }
      },
    };
  }

  function ensureDefs() {
    if (state.defs && state.defs.isConnected) return state.defs;
    let host = document.getElementById('bui-glass-lens-defs');
    if (!host) {
      host = document.createElementNS(NS, 'svg');
      host.id = 'bui-glass-lens-defs';
      host.setAttribute('width', '0');
      host.setAttribute('height', '0');
      host.setAttribute('aria-hidden', 'true');
      host.style.position = 'absolute';
      host.style.pointerEvents = 'none';
      (document.body || document.documentElement).appendChild(host);
    }
    let defs = host.querySelector('defs');
    if (!defs) {
      defs = document.createElementNS(NS, 'defs');
      host.appendChild(defs);
    }
    state.defs = defs;
    if (hasOptics()) global.CrewRouterLiquidOptics.registerDefsRoot(host);
    return defs;
  }

  function isVisible(el) {
    if (!el || !el.isConnected || el.hidden) return false;
    if (el.classList && el.classList.contains('bui-popover__panel')) {
      const host = el.closest ? el.closest('.bui-popover, .blora-popover') : null;
      if (host && !host.hasAttribute('open') && !host.hasAttribute('data-open')) return false;
    }
    return true;
  }

  function radiusOf(box) {
    if (global.getComputedStyle) {
      const raw = global.getComputedStyle(box).borderTopLeftRadius;
      const v = parseFloat(raw);
      if (Number.isFinite(v)) return v;
    }
    return 16;
  }

  function mountLens(el, profile, box) {
    if (!hasOptics() || !supported()) return null;
    let entry = state.lenses.get(el);
    if (entry && entry.profile === profile) {
      if (box) entry.box = box;
      applyLens(el);
      return entry;
    }
    if (entry) unmountLens(el);
    const defs = ensureDefs();
    const id = 'bui-lens-' + (++state.serial);
    const filter = global.CrewRouterLiquidOptics.createFilter(defs, id);
    entry = { filter, profile, box: box || el, el, key: '', url: 'url(#' + id + ')' };
    state.lenses.set(el, entry);
    let group = state.byBox.get(entry.box);
    if (!group) { group = new Set(); state.byBox.set(entry.box, group); }
    group.add(el);
    applyLens(el);
    return entry;
  }

  function applyLens(el) {
    const entry = state.lenses.get(el);
    if (!entry || !hasOptics()) return;
    if (!el.isConnected || !entry.box.isConnected) { unmountLens(el); return; }
    const w = Math.round(entry.box.offsetWidth || el.offsetWidth || 0);
    const h = Math.round(entry.box.offsetHeight || el.offsetHeight || 0);
    if (!w || !h) return;
    const r = Math.min(radiusOf(entry.box), w / 2, h / 2);
    const key = [w, h, r, entry.profile].join('|');
    if (entry.key === key) return;
    entry.key = key;
    const optics = global.CrewRouterLiquidOptics;
    const params = optics.lensParams(entry.profile, w, h, r, { surface: 'overlay' });
    if (!params) { unmountLens(el); return; }
    const map = optics.displacementMap(w, h, Object.assign({}, params, { r: Math.round(params.r) }));
    if (!map) { unmountLens(el); return; }
    entry.filter.setAttribute('width', w);
    entry.filter.setAttribute('height', h);
    optics.patchFilter(entry.filter, optics.filterMarkup(map, w, h, params));
    el.style.setProperty('--lens', entry.url);
    if (entry.box !== el) entry.box.style.setProperty('--lens', entry.url);
  }

  function unmountLens(el) {
    const entry = state.lenses.get(el);
    if (!entry) return;
    state.lenses.delete(el);
    const group = state.byBox.get(entry.box);
    if (group) {
      group.delete(el);
      if (!group.size) state.byBox.delete(entry.box);
    }
    if (entry.filter && entry.filter.remove) entry.filter.remove();
    if (el.style) el.style.removeProperty('--lens');
    if (entry.box && entry.box !== el && entry.box.style) entry.box.style.removeProperty('--lens');
  }

  function segmentItems(box) {
    const out = [];
    for (const child of Array.from(box.children || [])) {
      if (child.matches && child.matches(ITEM_SELECTOR) && !child.disabled) out.push(child);
    }
    return out;
  }

  function selectedItem(box) {
    for (const item of segmentItems(box)) {
      if (item.getAttribute('aria-checked') === 'true' || item.hasAttribute('data-active')) return item;
    }
    return null;
  }

  function geometryOf(box, item) {
    if (!box || !item || !box.getBoundingClientRect || !item.getBoundingClientRect) return null;
    const b = box.getBoundingClientRect();
    const r = item.getBoundingClientRect();
    if (!r.width || !r.height) return null;
    return { x: r.left - b.left, y: r.top - b.top, w: r.width, h: r.height };
  }

  function findChildByClass(box, className) {
    for (const child of Array.from(box.children || [])) {
      if (child.classList && child.classList.contains(className)) return child;
    }
    return null;
  }

  function positionDrop(box) {
    if (!box.isConnected) return;
    const drop = findChildByClass(box, 'bui-droplet');
    const rim = findChildByClass(box, 'bui-droplet-rim');
    if (!drop || !rim) return;
    const target = selectedItem(box);
    const g = target ? geometryOf(box, target) : null;
    if (!g) {
      drop.style.opacity = '0';
      rim.style.opacity = '0';
      box.removeAttribute('data-bui-droplet-ready');
      return;
    }
    for (const node of [drop, rim]) {
      node.style.opacity = '1';
      node.style.width = Math.round(g.w) + 'px';
      node.style.height = Math.round(g.h) + 'px';
      node.style.left = '0px';
      node.style.top = '0px';
      node.style.translate = g.x.toFixed(1) + 'px ' + g.y.toFixed(1) + 'px';
    }
    box.setAttribute('data-bui-droplet-ready', '');
    if (supported()) mountLens(rim, 'rim', drop);
  }

  // Dragging the droplet directly: dragging over another segment activates it
  // and stretches the glass capsule while the finger moves.
  function onDropletPointerDown(event) {
    if (event.button !== 0 || event.isPrimary === false || motionReduced()) return;
    const target = event.target;
    if (!target || typeof target.closest !== 'function') return;
    const box = target.closest('.bui-segmented');
    if (!box || !box.contains(target)) return;
    const start = target.closest(ITEM_SELECTOR);
    if (!start) return;
    const items = segmentItems(box);
    const startGeo = geometryOf(box, start);
    if (!startGeo || items.length < 2) return;
    const centers = items.map((it) => {
      const g = geometryOf(box, it);
      return { it, mid: g ? g.x + g.w / 2 : 0 };
    });
    const drag = { x0: event.clientX, id: event.pointerId, active: false, current: selectedItem(box) || start };
    const move = (e) => {
      if (e.pointerId !== drag.id || !box.isConnected) return;
      const dx = e.clientX - drag.x0;
      if (!drag.active && Math.abs(dx) < 5) return;
      drag.active = true;
      box.classList.add('bui-droplet-drag');
      const cursorX = startGeo.x + startGeo.w / 2 + dx;
      let best = centers[0], bestDist = Infinity;
      for (const c of centers) {
        const d = Math.abs(c.mid - cursorX);
        if (d < bestDist) { bestDist = d; best = c; }
      }
      if (best.it !== drag.current) {
        drag.current = best.it;
        if (typeof best.it.click === 'function') best.it.click();
      }
      const drop = findChildByClass(box, 'bui-droplet');
      const rim = findChildByClass(box, 'bui-droplet-rim');
      const sx = Math.min(1.24, Math.max(0.88, 1 + Math.abs(dx) * 0.002));
      const sy = Math.max(0.82, 2 - sx * 0.94);
      for (const node of [drop, rim]) if (node) node.style.scale = sx.toFixed(3) + ' ' + sy.toFixed(3);
    };
    const up = (e) => {
      if (e.pointerId !== drag.id) return;
      document.removeEventListener('pointermove', move, true);
      document.removeEventListener('pointerup', up, true);
      document.removeEventListener('pointercancel', up, true);
      box.classList.remove('bui-droplet-drag');
      const drop = findChildByClass(box, 'bui-droplet');
      const rim = findChildByClass(box, 'bui-droplet-rim');
      for (const node of [drop, rim]) if (node) node.style.scale = '';
      positionDrop(box);
      scheduleScan(document);
    };
    document.addEventListener('pointermove', move, true);
    document.addEventListener('pointerup', up, true);
    document.addEventListener('pointercancel', up, true);
  }

  function scanAll(root) {
    const scope = root && root.querySelectorAll ? root : document;
    for (const el of Array.from(state.lenses.keys())) {
      if (!el.isConnected) unmountLens(el);
    }
    for (const box of Array.from(state.boxes)) {
      if (!box.isConnected) state.boxes.delete(box);
    }
    scope.querySelectorAll(PANEL_SELECTOR).forEach((el) => { if (isVisible(el)) mountLens(el, 'panel'); });
    scope.querySelectorAll(CAPSULE_SELECTOR).forEach((el) => {
      if (isVisible(el)) mountLens(el, 'capsule');
      else if (state.lenses.has(el)) unmountLens(el);
    });
    scope.querySelectorAll(MENU_SELECTOR).forEach((el) => { if (isVisible(el)) mountLens(el, 'menu'); });
    // Custom-element <blora-select> popups live in shadow DOM: style them with
    // the official liquid menu recipe and mount the same edge lens on open.
    scope.querySelectorAll('blora-select').forEach((host) => {
      const sr = host.shadowRoot;
      if (!sr) return;
      if (!sr.querySelector('[data-bui-glass-style]')) {
        const style = document.createElement('style');
        style.setAttribute('data-bui-glass-style', '');
        style.textContent = [
          ':host { --blora-color-action-primary-tint: transparent; }',
          '.blora-select__trigger[aria-expanded="true"] { border-color: transparent; }',
          '.blora-select__popup { outline: 0 !important; border: 0 !important; border-radius: 18px !important; color: var(--lg-fg); background: var(--g-tint-menu, var(--blora-color-surface-default)) !important; -webkit-backdrop-filter: var(--lens, blur(18px)) !important; backdrop-filter: var(--lens, blur(18px)) !important; box-shadow: var(--g-depth, inset 0 1px 1px rgb(255 255 255 / .5)), var(--shadow-float, 0 22px 44px -16px rgb(0 0 0 / .3)) !important; }',
          '.blora-select__option { box-sizing: border-box; position: relative; min-height: 32px; border-radius: 12px; line-height: 18px; padding: 7px 12px 7px 32px; }',
          '.blora-select__option[aria-selected="true"] { color: var(--lg-accent-ink, var(--blora-color-action-primary-default)) !important; }',
          '.blora-select__option[data-selected] { background: transparent; }',
          '.blora-select__option:hover:not([data-active]) { background: var(--accent, var(--blora-color-action-primary-default)) !important; color: var(--on-accent, #fff) !important; }',
          '.blora-select__option[aria-selected="true"]::before { content: "\\2713"; position: absolute; inset-inline-start: 12px; color: inherit; }',
        ].join('\n');
        sr.appendChild(style);
      }
      const popup = sr.querySelector('.blora-select__popup, [part="popup"]');
      if (!popup) return;
      const open = host.hasAttribute('open') || host.hasAttribute('data-open') || popup.hasAttribute('data-open') || (host.getAttribute('aria-expanded') === 'true');
      // Custom element sets data-open on the popup element.
      const popupOpen = popup.hasAttribute('data-open') || open;
      if (popupOpen && isVisible(popup)) mountLens(popup, 'menu', popup);
      else if (state.lenses.has(popup)) unmountLens(popup);
    });
    scope.querySelectorAll(SEGMENT_SELECTOR).forEach((box) => { state.boxes.add(box); positionDrop(box); });
    if (state.ro) {
      // Incremental observation avoids disconnect()+re-observe of every glass
      // node on each scan (re-observing re-fires every ResizeObserver entry).
      const desired = new Set();
      for (const entry of state.lenses.values()) {
        if (entry.box) desired.add(entry.box);
        if (entry.box !== entry.el) desired.add(entry.el);
      }
      for (const box of state.boxes) desired.add(box);
      for (const target of Array.from(state.observed)) {
        if (!desired.has(target) || !target.isConnected) {
          state.ro.unobserve(target);
          state.observed.delete(target);
        }
      }
      for (const target of desired) {
        if (!state.observed.has(target)) {
          state.ro.observe(target);
          state.observed.add(target);
        }
      }
    }
  }

  function scheduleScan(root) {
    if (typeof document === 'undefined') return;
    const doc = document;
    const nextRoot = (root && root.querySelectorAll) ? root : doc;
    // Merge overlapping dirty subtrees without widening to `document` every time.
    const covered = state.pendingRoots.some((item) =>
      item === nextRoot || (item.contains && item.contains(nextRoot)));
    if (!covered) {
      state.pendingRoots = state.pendingRoots.filter((item) =>
        !(nextRoot.contains && nextRoot.contains(item)));
      state.pendingRoots.push(nextRoot);
    }
    if (state.scheduled) return;
    state.scheduled = true;
    const run = () => {
      state.scheduled = false;
      if (typeof document === 'undefined') { state.pendingRoots = []; return; }
      const targets = state.pendingRoots.filter((item) => item === doc || item.isConnected);
      state.pendingRoots = [];
      for (const target of targets) {
        try { scanAll(target); } catch (_) { /* CSS blur fallback remains */ }
      }
    };
    if (typeof global.requestAnimationFrame === 'function') global.requestAnimationFrame(run);
    else setTimeout(run, 16);
  }

  function start() {
    if (state.started || typeof document === 'undefined' || typeof document.addEventListener !== 'function') return;
    state.started = true;
    ensureWallpaper();
    state.scope = createScope();
    state.scope.listen(document, 'pointerdown', onDropletPointerDown, true);
    state.scope.listen(document, 'click', (event) => {
      const target = event.target;
      document.querySelectorAll('.bui-ui .bui-popover[open]').forEach((pop) => {
        if (target && target.closest && pop.contains(target)) return;
        pop.removeAttribute('open');
        const panel = pop.querySelector('.bui-popover__panel');
        if (panel) panel.removeAttribute('data-open');
        const trigger = pop.querySelector('.bui-popover__trigger');
        if (trigger) trigger.setAttribute('aria-expanded', 'false');
        scheduleScan(document);
      });
    });
    for (const type of ['blora-open', 'blora-close', 'toggle']) {
      state.scope.listen(document, type, () => scheduleScan(document), true);
    }
    if (typeof ResizeObserver !== 'undefined') {
      state.ro = new ResizeObserver((entries) => {
        for (const entry of entries) {
          const t = entry.target;
          if (t.classList && t.classList.contains('bui-segmented')) positionDrop(t);
          const related = new Set();
          if (state.lenses.has(t)) related.add(t);
          for (const el of state.byBox.get(t) || []) related.add(el);
          for (const el of related) {
            const lens = state.lenses.get(el);
            if (lens) { lens.key = ''; applyLens(el); }
          }
        }
      });
    }
    if (typeof MutationObserver !== 'undefined') {
      // Streaming transcript nodes and text spans are not glass controls: only
      // rescan subtrees that actually introduce glass/menu/segment/select roots,
      // and prune disconnected lenses cheaply on removals.
      const CANDIDATE_SELECTOR = [
        PANEL_SELECTOR, CAPSULE_SELECTOR, MENU_SELECTOR, SEGMENT_SELECTOR, 'blora-select', '.bui-ui', '.lg-glass',
      ].join(',');
      state.mo = new MutationObserver((records) => {
        let dirtyRoots = [];
        let removed = false;
        for (const record of records) {
          if (record.removedNodes && record.removedNodes.length) removed = true;
          for (const node of record.addedNodes || []) {
            if (!node || node.nodeType !== 1 || typeof node.matches !== 'function') continue;
            if (node.matches(CANDIDATE_SELECTOR) ||
                (node.querySelector && node.querySelector(CANDIDATE_SELECTOR))) {
              dirtyRoots.push(node);
            }
          }
        }
        if (removed) {
          for (const el of Array.from(state.lenses.keys())) {
            if (!el.isConnected) unmountLens(el);
          }
          for (const box of Array.from(state.boxes)) {
            if (!box.isConnected) state.boxes.delete(box);
          }
        }
        // Collapse nested candidate subtrees so one inner component is not
        // scanned twice alongside its ancestor in the same mutation batch.
        dirtyRoots = dirtyRoots.filter((root, index, all) =>
          !all.some((other, otherIndex) => otherIndex !== index && other.contains(root)));
        for (const root of dirtyRoots) scheduleScan(root);
      });
      state.mo.observe(document.documentElement, { childList: true, subtree: true });
    }
    if (global.CrewRouterLiquidSwitch && typeof global.CrewRouterLiquidSwitch.mount === 'function') {
      global.CrewRouterLiquidSwitch.mount(
        state.scope,
        () => !motionReduced(),
        () => (supported() && hasOptics()) ? ensureDefs() : null,
      );
    }
    scheduleScan(document);
  }

  if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start, { once: true });
    else setTimeout(start, 0);
  }

  // After a full inner re-render the fresh DOM has no transition history;
  // position drops immediately and scan lenses.
  function positionAllDroplets(container) {
    if (!container || !container.querySelectorAll) return;
    container.querySelectorAll('.bui-segmented').forEach((box) => positionDrop(box));
    scheduleScan(container);
  }

  global.BloraUIGlass = { start, scheduleScan, scanAll, positionDrop, positionAllDroplets };
}(typeof globalThis !== 'undefined' ? globalThis : window));
// Mirror onto window when it is a distinct object (embedded/test sandboxes).
if (typeof window !== 'undefined' && window !== globalThis && globalThis.BloraUIGlass) {
  window.BloraUIGlass = globalThis.BloraUIGlass;
}
