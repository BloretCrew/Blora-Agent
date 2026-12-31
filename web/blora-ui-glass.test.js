// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

// Integration test for the Liquid Glass optics pipeline used by Intelligent UI:
// loads the real web/liquid-optics.js and web/liquid-switch.js into a
// VM sandbox alongside web/blora-ui-glass.js and web/blora-ui.js, and asserts:
//   - glass panels and floating menus get an SVG feDisplacementMap lens (`--lens`)
//   - segmented controls position their droplet over the selected item
//   - pressed switches receive the glass thumb lens (`--switch-lens`)
//   - non-lens environments (e.g. Firefox / reduced motion) fall back cleanly.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function buildSandbox({ supportsLens = true, reduceMotion = false } = {}) {
  function makeNode(tag) {
    const n = new SandboxElement(tag);
    return n;
  }
  class SandboxElement {
    constructor(tag) {
      this.tagName = tag.toUpperCase();
      this.nodeName = this.tagName;
      this.tag = tag;
      this.children = [];
      this.childNodes = [];
      this.parentNode = null;
      this.parentElement = null;
      this.nodeType = tag === '#fragment' ? 11 : 1;
      this.attrs = {};
      this.dataset = new Proxy({}, {
        get(target, prop) { return target[prop]; },
        set(target, prop, value) {
          target[prop] = value;
          const kebab = 'data-' + String(prop).replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());
          self.attrs[kebab] = String(value);
          return true;
        },
        deleteProperty(target, prop) {
          delete target[prop];
          const kebab = 'data-' + String(prop).replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());
          delete self.attrs[kebab];
          return true;
        },
      });
      this.listeners = {};
      this._text = '';
      this.offsetWidth = 0;
      this.offsetHeight = 0;
      this.disabled = false;
      const self = this;
      this.style = {
        _p: {},
        setProperty(k, v) { this._p[k] = String(v); },
        removeProperty(k) { delete this._p[k]; },
        getPropertyValue(k) { return this._p[k] || ''; },
      };
      Object.defineProperty(this, 'innerHTML', {
        get() { return self._html || ''; },
        set(v) {
          self._html = String(v);
          self.children = [];
          // Parse tags roughly so querySelectorAll/tagName checks on SVG filters work.
          const tagRe = /<(fe\w+|filter)\b([^>]*)>/g;
          let m;
          while ((m = tagRe.exec(self._html))) {
            const child = new SandboxElement(m[1]);
            const attrRe = /([\w:-]+)="([^"]*)"/g;
            let a;
            while ((a = attrRe.exec(m[2]))) child.setAttribute(a[1], a[2]);
            child.parentNode = self;
            self.children.push(child);
          }
        },
      });
    }
    get previousElementSibling() { const p = this.parentNode; if (!p) return null; const i = p.children.indexOf(this); return i > 0 ? p.children[i - 1] : null; }
    get id() { return this.attrs.id || ''; }
    set id(v) { this.attrs.id = String(v); }
    get className() { return Object.keys(this._cls()).join(' '); }
    set className(v) {
      this._clsMap = {};
      for (const token of String(v || '').split(/\s+/).filter(Boolean)) this._clsMap[token] = true;
    }
    _cls() { this._clsMap ||= {}; return this._clsMap; }
    classListProxy() {}
    get isConnected() { return true; }
    setAttribute(k, v) { this.attrs[k] = String(v); if (k === 'class') this.className = v; }
    getAttribute(k) { return k in this.attrs ? this.attrs[k] : null; }
    hasAttribute(k) { return k in this.attrs; }
    removeAttribute(k) { delete this.attrs[k]; }
    get classList() {
      const map = this._cls();
      return {
        add: (...names) => names.forEach((n) => { map[n] = true; }),
        remove: (...names) => names.forEach((n) => { delete map[n]; }),
        toggle: (n) => { if (map[n]) delete map[n]; else map[n] = true; },
        contains: (n) => !!map[n],
      };
    }
    appendChild(child) {
      if (child.nodeType === 11) {
        for (const c of [...child.children]) this.appendChild(c);
        child.children = [];
        return child;
      }
      if (child.parentNode) child.parentNode.removeChild(child);
      child.parentNode = this;
      child.parentElement = this;
      this.children.push(child);
      this.childNodes = this.children;
      return child;
    }
    append(...children) { children.forEach((c) => this.appendChild(c)); }
    insertBefore(child, ref) {
      const idx = this.children.indexOf(ref);
      if (idx < 0) return this.appendChild(child);
      if (child.parentNode) child.parentNode.removeChild(child);
      child.parentNode = this;
      this.children.splice(idx, 0, child);
      this.childNodes = this.children;
      return child;
    }
    removeChild(child) {
      const idx = this.children.indexOf(child);
      if (idx >= 0) { this.children.splice(idx, 1); this.childNodes = this.children; }
      child.parentNode = null;
      return child;
    }
    remove() { if (this.parentNode) this.parentNode.removeChild(this); }
    replaceChildren(...children) {
      for (const c of [...this.children]) this.removeChild(c);
      children.forEach((c) => this.appendChild(c));
    }
    contains(node) { let cur = node; while (cur) { if (cur === this) return true; cur = cur.parentNode; } return false; }
    matches(selector) {
      return String(selector).split(',').some((part) => {
        let sel = part.trim();
        if (!sel || sel === '*') return true;
        if (sel.endsWith(':enabled')) { if (this.disabled) return false; sel = sel.slice(0, -8); }
        const typeMatch = /^(\w+)\[type="([^"]+)"\]$/.exec(sel);
        if (typeMatch) return this.tagName === typeMatch[1].toUpperCase() && (this.getAttribute('type') || this.type) === typeMatch[2];
        if (sel.startsWith('.')) return this.classList.contains(sel.slice(1));
        return this.tagName === sel.toUpperCase();
      });
    }
    closest(selector) {
      let cur = this;
      while (cur) { if (cur.matches && cur.matches(selector)) return cur; cur = cur.parentNode; }
      return null;
    }
    querySelectorAll(selector) {
      const out = [];
      const walk = (node) => {
        for (const c of node.children) { if (c.matches && c.matches(selector)) out.push(c); walk(c); }
      };
      walk(this);
      return out;
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
    addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
    removeEventListener(type, fn) {
      if (!this.listeners[type]) return;
      this.listeners[type] = this.listeners[type].filter((f) => f !== fn);
    }
    dispatchEvent(event) {
      for (const fn of this.listeners[event.type] || []) fn(Object.assign({ target: this, preventDefault() {}, stopPropagation() {}, stopImmediatePropagation() {} }, event));
      return true;
    }
    get _w() {
      if (this.offsetWidth) return this.offsetWidth;
      const v = parseFloat(this.style.getPropertyValue('width') || '');
      return Number.isFinite(v) ? v : 0;
    }
    get _h() {
      if (this.offsetHeight) return this.offsetHeight;
      const v = parseFloat(this.style.getPropertyValue('height') || '');
      return Number.isFinite(v) ? v : 0;
    }
    getBoundingClientRect() {
      if (typeof this._rect === 'function') return this._rect();
      const tr = (this.style.getPropertyValue('translate') || '0px 0px').split(' ');
      const tx = parseFloat(tr[0]) || 0, ty = parseFloat(tr[1]) || 0;
      return { left: (this._left || 0) + tx, top: (this._top || 0) + ty, width: this._w, height: this._h };
    }
  }
  const rootEl = makeNode('html');
  const body = makeNode('body');
  rootEl.appendChild(body);
  const docListeners = {};
  const document = {
    readyState: 'complete',
    documentElement: rootEl,
    body,
    head: makeNode('head'),
    createElement: makeNode,
    createElementNS: (_ns, t) => makeNode(t),
    createDocumentFragment: () => makeNode('#fragment'),
    createTextNode: (text) => { const n = makeNode('#text'); n._text = String(text); n.nodeType = 3; return n; },
    getElementById(id) {
      const all = rootEl.querySelectorAll('*').concat(rootEl);
      return all.find((el) => el.attrs && el.attrs.id === id) || null;
    },
    querySelectorAll(s) { return rootEl.querySelectorAll(s); },
    querySelector(s) { return rootEl.querySelector(s) || null; },
    addEventListener(type, fn) { (docListeners[type] ||= []).push(fn); },
    removeEventListener(type, fn) {
      if (docListeners[type]) docListeners[type] = docListeners[type].filter((f) => f !== fn);
    },
    dispatchEvent(ev) { for (const fn of docListeners[ev.type] || []) fn(ev); return true; },
  };
  const sandbox = {
    document,
    navigator: { userAgent: 'Mozilla/5.0 Chrome/130.0.0.0' },
    CSS: { supports: () => supportsLens },
    Element: SandboxElement,
    Node: SandboxElement,
    Event: function (type, opts) { return Object.assign({ type, bubbles: true }, opts); },
    CustomEvent: function (type, opts) { return Object.assign({ type, bubbles: true }, opts); },
    matchMedia: () => ({ matches: false, addEventListener() {} }),
    localStorage: { getItem: () => null, setItem() {} },
    requestAnimationFrame: () => 1,
    cancelAnimationFrame() {},
    setTimeout, clearTimeout, performance,
    MutationObserver: class { observe() {} disconnect() {} },
    ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
    getComputedStyle: () => ({ borderTopLeftRadius: '24px' }),
    URL, Blob, Uint8Array, DataView, console,
  };
  const winListeners = {};
  sandbox.addEventListener = (type, fn) => { (winListeners[type] ||= []).push(fn); };
  sandbox.removeEventListener = (type, fn) => { if (winListeners[type]) winListeners[type] = winListeners[type].filter((f) => f !== fn); };
  sandbox.dispatchEvent = (ev) => { for (const fn of winListeners[ev.type] || []) fn(ev); return true; };
  sandbox.window = sandbox;
  sandbox.globalThis = sandbox;
  if (reduceMotion) rootEl.setAttribute('data-reduce-motion', 'true');
  const context = vm.createContext(sandbox);
  const rootDir = path.resolve(__dirname, '..');
  for (const file of [
    'web/liquid-optics.js',
    'web/liquid-switch.js',
    'web/blora-ui-glass.js',
    'web/blora-ui-charts.js',
    'web/blora-ui.js',
  ]) {
    vm.runInContext(fs.readFileSync(path.join(rootDir, file), 'utf8'), context, { filename: file });
  }
  return { context, document, body, docListeners, makeNode };
}

test('glass panels, popover menus and droplet rims mount SVG refraction lenses', () => {
  const { context, document, body } = buildSandbox();
  const host = document.createElement('div');
  body.appendChild(host);
  const source = [
    '$m = "a"',
    's = SegmentedControl($m, ["a", "b"])',
    'pop = Popover("详情", [Text("弹层内容")])',
    'card = Card([s, pop], "soft")',
    'root = Col([card], 2)',
  ].join('\n') + '\n';
  context.__host = host;
  vm.runInContext('BloraUI.mount("glass-it", __host, ' + JSON.stringify(source) + ');', context);

  // Give panels and segments measurable geometry (VM nodes default to 0x0).
  for (const el of host.querySelectorAll('.bui-glass')) { el.offsetWidth = 420; el.offsetHeight = 220; }
  const seg = host.querySelectorAll('.bui-segmented')[0];
  seg.offsetWidth = 200; seg.offsetHeight = 34;
  const items = seg.querySelectorAll('.bui-segment');
  items.forEach((it, i) => {
    it.offsetWidth = 90; it.offsetHeight = 28;
    it.getBoundingClientRect = () => ({ left: 8 + i * 90, top: 3, width: 90, height: 28 });
  });
  seg.getBoundingClientRect = () => ({ left: 5, top: 0, width: 200, height: 34 });

  context.BloraUIGlass.scanAll(document);
  const dropNode = host.querySelectorAll('.bui-droplet')[0];
  const rimNode = host.querySelectorAll('.bui-droplet-rim')[0];
  dropNode.offsetWidth = 90; dropNode.offsetHeight = 28;
  rimNode.offsetWidth = 90; rimNode.offsetHeight = 28;
  context.BloraUIGlass.scanAll(document);

  const card = host.querySelectorAll('.bui-glass')[0];
  const rim = host.querySelectorAll('.bui-droplet-rim')[0];
  const drop = host.querySelectorAll('.bui-droplet')[0];
  assert.match(card.style.getPropertyValue('--lens'), /^url\(#bui-lens-\d+\)$/);
  assert.match(rim.style.getPropertyValue('--lens'), /^url\(#bui-lens-\d+\)$/);
  assert.equal(drop.style.translate, '3.0px 3.0px');

  // Popover panel opens and gets its own refraction lens.
  const trigger = host.querySelectorAll('.bui-popover__trigger')[0];
  trigger.dispatchEvent({ type: 'click' });
  const panel = host.querySelectorAll('.bui-popover__panel')[0];
  assert.equal(panel.hasAttribute('data-open'), true);
  panel.offsetWidth = 240; panel.offsetHeight = 120;
  context.BloraUIGlass.scanAll(document);
  assert.match(panel.style.getPropertyValue('--lens'), /^url\(#bui-lens-\d+\)$/);

  // The created <filter> elements contain real feDisplacementMap primitives.
  const defsHost = document.getElementById('bui-glass-lens-defs');
  assert.ok(defsHost, 'expected #bui-glass-lens-defs in the document');
  const filters = defsHost.querySelectorAll('filter');
  assert.ok(filters.length >= 3, 'expected filters for card, rim and popover');
  const dispCount = filters.filter((f) => String(f.innerHTML).includes('feDisplacementMap')).length;
  assert.ok(dispCount >= 3, `expected feDisplacementMap in lenses, got ${dispCount}`);
});

test('pressed switches receive the official glass thumb lens from liquid-switch.js', () => {
  const { context, document, body, docListeners } = buildSandbox();
  // Start blora-ui-glass (it attaches the official liquid-switch handler on document).
  context.BloraUIGlass.start();
  const wrap = document.createElement('div');
  wrap.className = 'bui-ui lg-scope';
  const label = document.createElement('label');
  label.className = 'blora-switch';
  const input = document.createElement('input');
  input.setAttribute('type', 'checkbox');
  const track = document.createElement('span');
  track.className = 'blora-switch__track';
  label.appendChild(input);
  label.appendChild(track);
  wrap.appendChild(label);
  body.appendChild(wrap);

  for (const fn of docListeners.pointerdown || []) {
    fn({ target: track, button: 0, isPrimary: true, pointerId: 7, clientX: 10 });
  }
  assert.equal(track.hasAttribute('data-switch-held'), true);
  assert.match(track.style.getPropertyValue('--switch-lens'), /crewrouter-liquid-switch/);
  for (const fn of docListeners.pointerup || []) fn({ target: track, pointerId: 7, type: 'pointerup' });
  assert.equal(track.hasAttribute('data-switch-held'), false);
});

test('environments without displacement-filter support keep CSS blur fallback (no --lens)', () => {
  const { context, document, body } = buildSandbox({ supportsLens: false });
  const host = document.createElement('div');
  host.offsetWidth = 400; host.offsetHeight = 200;
  body.appendChild(host);
  context.__host = host;
  vm.runInContext('BloraUI.mount("no-lens", __host, ' + JSON.stringify('$x = 1\nroot = Card([Text($x)], "soft")') + ');', context);
  context.BloraUIGlass.scanAll(document);
  const card = host.querySelectorAll('.bui-glass')[0];
  assert.equal(card.style.getPropertyValue('--lens'), '');
  assert.equal(card.classList.contains('bui-glass'), true);
});

test('runtime reconciliation keeps the droplet element and its rim lens attached across selection changes', () => {
  const { context, document, body } = buildSandbox();
  const host = document.createElement('div');
  body.appendChild(host);
  const source = '$v = "a"\ns = SegmentedControl($v, ["a", "b"])\nroot = Col([s])\n';
  context.__host = host;
  context.__src = source;
  vm.runInContext('globalThis.__rt = BloraUI.createRuntime({ uiId: "reconcile-lens" }); __rt.mount(__host, __src);', context);

  const seg = host.querySelector('.bui-segmented');
  seg.getBoundingClientRect = () => ({ left: 0, top: 0, width: 200, height: 36 });
  const items = host.querySelectorAll('.bui-segment');
  items[0].getBoundingClientRect = () => ({ left: 4, top: 4, width: 96, height: 28 });
  items[1].getBoundingClientRect = () => ({ left: 100, top: 4, width: 96, height: 28 });
  for (const it of items) { it.offsetWidth = 96; it.offsetHeight = 28; }
  // Pre-size droplet boxes (in a browser positionDrop's inline width/height set offsetWidth).
  for (const el of host.querySelectorAll('.bui-droplet, .bui-droplet-rim')) { el.offsetWidth = 96; el.offsetHeight = 28; }
  context.__host = host;
  vm.runInContext('BloraUIGlass.positionAllDroplets(__host)', context);

  const drop = seg.querySelector('.bui-droplet');
  const rim = seg.querySelector('.bui-droplet-rim');
  assert.equal(drop.style.translate, '4.0px 4.0px');
  const rimLens = rim.style.getPropertyValue('--lens');
  assert.ok(rimLens.includes('url(#bui-lens-'), rimLens);

  items[1].dispatchEvent({ type: 'click', target: items[1], currentTarget: items[1] });
  assert.equal(host.querySelector('.bui-droplet'), drop, 'droplet element identity preserved');
  assert.equal(host.querySelector('.bui-droplet-rim'), rim, 'rim element identity preserved');
  assert.equal(drop.style.translate, '100.0px 4.0px');
  assert.equal(rim.style.getPropertyValue('--lens'), rimLens, 'rim refraction lens stays attached');
});

test('chat glass capsules (.bui-glass-capsule) mount a refraction lens and skip hidden nodes', () => {
  const { context, document, body } = buildSandbox();
  const host = document.createElement('div');
  body.appendChild(host);
  const pill = document.createElement('button');
  pill.className = 'blora-button bui-glass-capsule';
  pill.offsetWidth = 220; pill.offsetHeight = 34;
  host.appendChild(pill);
  const notice = document.createElement('div');
  notice.className = 'ba-notice bui-glass-capsule';
  notice.offsetWidth = 640; notice.offsetHeight = 44;
  host.appendChild(notice);
  const hiddenPill = document.createElement('button');
  hiddenPill.className = 'bui-glass-capsule';
  hiddenPill.hidden = true;
  host.appendChild(hiddenPill);

  context.BloraUIGlass.scanAll(document);
  assert.match(pill.style.getPropertyValue('--lens'), /^url\(#bui-lens-\d+\)$/);
  assert.match(notice.style.getPropertyValue('--lens'), /^url\(#bui-lens-\d+\)$/);
  assert.notEqual(pill.style.getPropertyValue('--lens'), notice.style.getPropertyValue('--lens'));
  assert.equal(hiddenPill.style.getPropertyValue('--lens'), '');

  pill.hidden = true;
  context.BloraUIGlass.scanAll(document);
  assert.equal(pill.style.getPropertyValue('--lens'), '', 'lens detaches once capsule is hidden');
});
