// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

// Integration tests for the Blora UI runtime: mount, state updates, actions,
// shared state across streaming remounts, and persistence. Uses a tiny fake
// DOM so no browser is needed.

const test = require('node:test');
const assert = require('node:assert/strict');

function createFakeDom() {
  class Node {
    constructor(tag) {
      this.tagName = tag;
      this.children = [];
      this.parentNode = null;
      this.attrs = {};
      this.style = {
        setProperty(name, value) { this[name] = String(value); },
        removeProperty(name) { delete this[name]; },
        getPropertyValue(name) { return this[name] || ''; },
      };
      this.dataset = {};
      this.listeners = {};
      this.disabled = false;
      this.value = '';
      this._text = '';
      this.classList = {
        _set: new Set(),
        add: (...names) => names.forEach(n => this.classList._set.add(n)),
        remove: (...names) => names.forEach(n => this.classList._set.delete(n)),
        toggle: (n) => (this.classList._set.has(n) ? this.classList._set.delete(n) : this.classList._set.add(n)),
        contains: (n) => this.classList._set.has(n),
      };
    }
    matches(selector) {
      return selector.split(',').some((part) => {
        const sel = part.trim();
        if (sel.startsWith('.')) return this.classList.contains(sel.slice(1));
        return this.tagName === sel;
      });
    }
    closest(selector) {
      let cur = this;
      while (cur) { if (cur.matches && cur.matches(selector)) return cur; cur = cur.parentNode; }
      return null;
    }
    click() { this.dispatch('click'); }
    get className() { return Array.from(this.classList._set).join(' '); }
    set className(v) {
      this.classList._set = new Set(String(v || '').split(/\s+/).filter(Boolean));
    }
    setAttribute(name, value) {
      this.attrs[name] = String(value);
      if (name === 'style') {
        for (const part of String(value).split(';')) {
          const [k, ...rest] = part.split(':');
          if (k && rest.length) this.style[k.trim()] = rest.join(':').trim();
        }
      }
    }
    getAttribute(name) { return this.attrs[name]; }
    hasAttribute(name) { return Object.prototype.hasOwnProperty.call(this.attrs, name); }
    removeAttribute(name) { delete this.attrs[name]; }
    appendChild(child) {
      if (child.tagName === '#fragment') {
        for (const node of child.children) this.appendChild(node);
        child.children = [];
        return child;
      }
      child.parentNode = this;
      this.children.push(child);
      return child;
    }
    insertBefore(child, ref) {
      if (child.tagName === '#fragment') {
        for (const n of child.children.slice()) this.insertBefore(n, ref);
        child.children = [];
        return child;
      }
      if (child.parentNode) child.parentNode.removeChild(child);
      const idx = ref ? this.children.indexOf(ref) : -1;
      if (idx < 0) this.children.push(child);
      else this.children.splice(idx, 0, child);
      child.parentNode = this;
      return child;
    }
    removeChild(child) {
      const idx = this.children.indexOf(child);
      if (idx >= 0) this.children.splice(idx, 1);
      child.parentNode = null;
      return child;
    }
    get childNodes() { return this.children; }
    replaceChildren(...nodes) {
      for (const c of this.children.slice()) c.parentNode = null;
      this.children = [];
      for (const node of nodes) this.appendChild(node);
    }
    get textContent() {
      if (this.children.length) return this.children.map(c => c.textContent).join('');
      return this._text;
    }
    set textContent(v) {
      this.children = [];
      this._text = String(v);
    }
    addEventListener(type, fn) {
      (this.listeners[type] ||= []).push(fn);
    }
    dispatch(type, event) {
      const ev = { preventDefault() {}, target: this, ...event };
      for (const fn of this.listeners[type] || []) fn(ev);
    }
    get isConnected() {
      // Fake-DOM trees passed to mount()/tests represent live document trees.
      return true;
    }
    contains(node) {
      let cur = node;
      while (cur) { if (cur === this) return true; cur = cur.parentNode; }
      return false;
    }
    querySelector(selector) {
      const match = (node) => {
        if (selector === '[data-ui-path]') return node.dataset && node.dataset.uiPath !== undefined;
        const m = /^\[data-ui-path="([^"]+)"\]$/.exec(selector);
        if (m) return node.dataset && node.dataset.uiPath === m[1];
        if (selector.startsWith('.')) return node.classList.contains(selector.slice(1));
        return false;
      };
      const walk = (node) => {
        for (const child of node.children) {
          if (match(child)) return child;
          const found = walk(child);
          if (found) return found;
        }
        return null;
      };
      return walk(this);
    }
    querySelectorAll(selector) {
      const out = [];
      const match = (node) => selector.split(',').some((part) => {
        const sel = part.trim();
        if (sel === '[data-ui-binding]') return node.dataset && node.dataset.uiBinding !== undefined;
        if (sel.startsWith('.')) return node.classList && node.classList.contains(sel.slice(1));
        return node.tagName === sel;
      });
      const walk = (node) => {
        for (const child of node.children) {
          if (match(child)) out.push(child);
          walk(child);
        }
      };
      walk(this);
      return out;
    }
    focus() { document.activeElement = this; }
  }
  const document = {
    activeElement: null,
    createElement: (tag) => new Node(tag),
    createElementNS: (_ns, tag) => new Node(tag),
    createTextNode: (text) => { const n = new Node('#text'); n._text = String(text); return n; },
    createDocumentFragment: () => new Node('#fragment'),
  };
  return { Node, document };
}

const CALC = `$monthly = 500
$years = 10
slider = Slider($monthly, 0, 2000, 100, "每月储蓄", "$")
total = Title(@Format($monthly * 12 * $years, "currency"), "2xl")
reset = Button("重置", @Reset())
send = Button("发给助手", @ToAssistant("帮我调整储蓄计划"))
root = Col([total, slider, reset, send], 2)
`;

test('runtime mounts, reacts to input events and dispatches actions', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  const ui = require('./blora-ui.js');
  const container = document.createElement('div');
  const toAssistant = [];
  const rt = ui.createRuntime({ uiId: 'test-ui', onToAssistant: (msg, ctx) => toAssistant.push({ msg, ctx }) });
  rt.mount(container, CALC);

  // Initial render shows the computed total.
  assert.equal(container.textContent.includes('$60,000'), true, container.textContent);

  // Dragging the slider updates state and recomputes the text.
  const slider = container.querySelectorAll('[data-ui-binding]')[0];
  assert.equal(slider.dataset.uiBinding, 'monthly');
  slider.value = '1000';
  slider.dispatch('input');
  assert.equal(container.textContent.includes('$120,000'), true, container.textContent);
  assert.equal(rt.sharedState().get('monthly'), 1000);

  // Button actions: reset restores the default, ToAssistant sends with context.
  const buttons = [];
  const walk = (node) => {
    if (node.tagName === 'button') buttons.push(node);
    node.children.forEach(walk);
  };
  walk(container);
  buttons[0].dispatch('click');
  assert.equal(rt.sharedState().get('monthly'), 500);
  assert.equal(container.textContent.includes('$60,000'), true);
  buttons[1].dispatch('click');
  assert.equal(toAssistant.length, 1);
  assert.equal(toAssistant[0].msg, '帮我调整储蓄计划');
  assert.equal(toAssistant[0].ctx.uiId, 'test-ui');
  assert.equal(toAssistant[0].ctx.values.monthly, 500);
  delete global.document;
  delete global.window;
});

test('state survives remounts with the same ui id (streaming update)', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  const ui = require('./blora-ui.js');
  const uiId = 'stream-ui-' + Math.random();
  const host1 = document.createElement('div');
  const rt1 = ui.mount(uiId, host1, CALC);
  const slider = host1.querySelectorAll('[data-ui-binding]')[0];
  slider.value = '1500';
  slider.dispatch('input');
  assert.equal(rt1.sharedState().get('monthly'), 1500);

  // A later streaming update arrives with the same ui id: the value the user
  // already picked must not jump back to the default.
  const host2 = document.createElement('div');
  const rt2 = ui.mount(uiId, host2, CALC + 'extra = Text("完成")\n', { streaming: true });
  assert.equal(rt2.sharedState().get('monthly'), 1500);
  assert.equal(host2.textContent.includes('$180,000'), true, host2.textContent);
  delete global.document;
  delete global.window;
});

test('mount is keyed by ui id and isolates separate interfaces', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  const ui = require('./blora-ui.js');
  const hostA = document.createElement('div');
  const hostB = document.createElement('div');
  ui.mount('iso-a', hostA, CALC);
  ui.mount('iso-b', hostB, CALC);
  const sliderA = hostA.querySelectorAll('[data-ui-binding]')[0];
  sliderA.value = '1000';
  sliderA.dispatch('input');
  assert.equal(hostA.textContent.includes('$120,000'), true);
  assert.equal(hostB.textContent.includes('$60,000'), true);
  delete global.document;
  delete global.window;
});

test('invalid programs and action safety', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  const ui = require('./blora-ui.js');
  const host = document.createElement('div');
  const rt = ui.createRuntime({ uiId: 'bad' });
  rt.mount(host, 'root = Missing("x")');
  assert.equal(host.textContent.includes('界面无法渲染'), true, host.textContent);

  // @OpenUrl rejects javascript: URLs at evaluation time; the program then
  // renders an error instead of executing anything.
  const host2 = document.createElement('div');
  const rt2 = ui.createRuntime({ uiId: 'bad-url' });
  rt2.mount(host2, 'root = Col([Button("x", @OpenUrl("javascript:alert(1)"))], 2)');
  assert.equal(host2.textContent.includes('界面无法渲染'), true, host2.textContent);
  delete global.document;
  delete global.window;
});

test('@ToAssistant submits once per click even when clicked twice', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  const ui = require('./blora-ui.js');
  const container = document.createElement('div');
  const toAssistant = [];
  const rt = ui.createRuntime({ uiId: 'once-ui-' + Math.random(), onToAssistant: (msg, ctx) => toAssistant.push({ msg, ctx }) });
  rt.mount(container, CALC);
  const buttons = [];
  const walk = (node) => { if (node.tagName === 'button') buttons.push(node); node.children.forEach(walk); };
  walk(container);
  const send = buttons[1];
  send.dispatch('click');
  send.dispatch('click');
  assert.equal(toAssistant.length, 1);
  assert.equal(send.disabled, true);
  delete global.document;
  delete global.window;
});

function findAll(root, predicate, out = []) {
  if (predicate(root)) out.push(root);
  for (const child of root.children || []) findAll(child, predicate, out);
  return out;
}

test('renders Blora 2 native controls with Liquid Glass hooks', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  const ui = require('./blora-ui.js');
  const container = document.createElement('div');
  const source = [
    '$mode = "fast"',
    '$on = true',
    '$n = 4',
    'modePicker = SegmentedControl($mode, ["fast", "slow"], true)',
    'opt = Checkbox($on, "启用同步")',
    'vol = Slider($n, 0, 10, 1, "音量", "%")',
    'b = Button("应用", @Set($n, 5), "solid")',
    'badge = Badge("实时", "success")',
    'card = Card([modePicker, opt, vol, b, badge], "soft")',
    'root = Col([card], 2)',
  ].join('\n') + '\n';
  const rt = ui.createRuntime({ uiId: 'glass-ui' });
  rt.mount(container, source);

  // Root carries lg-scope so liquid-glass.css (.lg-page, .lg-scope) rules apply.
  assert.equal(container.classList.contains('lg-scope'), true);
  assert.equal(container.classList.contains('bui-ui'), true);

  // Soft card is a glass panel.
  const cards = findAll(container, n => n.classList && n.classList.contains('bui-glass'));
  assert.ok(cards.length >= 1, 'expected a liquid glass panel');
  assert.ok(cards[0].classList.contains('blora-card'));

  // Segmented control: recessed .blora-segmented rail + droplet + optical rim + active item.
  const seg = findAll(container, n => n.classList && n.classList.contains('bui-segmented'))[0];
  assert.ok(seg.classList.contains('blora-segmented'));
  const drop = findAll(seg, n => n.classList && n.classList.contains('bui-droplet'));
  const rim = findAll(seg, n => n.classList && n.classList.contains('bui-droplet-rim'));
  assert.equal(drop.length, 1);
  assert.equal(rim.length, 1);
  const activeSeg = findAll(seg, n => n.getAttribute && n.getAttribute('data-active') !== undefined);
  assert.equal(activeSeg.length, 1);
  assert.equal(activeSeg[0].textContent, 'fast');

  // Checkbox: Blora 2 structure label.blora-checkbox > input + .blora-checkbox__box + label text.
  const checks = findAll(container, n => n.tagName === 'label' && n.classList.contains('blora-checkbox'));
  assert.equal(checks.length, 1);
  const checkInput = checks[0].children[0];
  assert.equal(checkInput.tagName, 'input');
  assert.equal(checks[0].children[1].className, 'blora-checkbox__box');
  checkInput.checked = false;
  checkInput.dispatch('change');
  assert.equal(rt.sharedState().get('on'), false);

  // Slider uses .blora-slider__input and updates --blora-slider-fill immediately.
  const range = findAll(container, n => n.classList && n.classList.contains('blora-slider__input'))[0];
  assert.ok(range);
  range.value = '8';
  range.dispatch('input');
  assert.equal(rt.sharedState().get('n'), 8);

  // Primary button maps to Blora 2 data-variant="primary".
  const buttons = findAll(container, n => n.tagName === 'button' && n.classList.contains('blora-button'));
  const apply = buttons.find(b => b.textContent.includes('应用'));
  assert.ok(apply, 'Blora button rendered');
  assert.equal(apply.getAttribute('data-variant'), 'primary');

  // Badge renders as .blora-tag with tinted variant.
  const tags = findAll(container, n => n.classList && n.classList.contains('blora-tag'));
  assert.equal(tags.length, 1);
  assert.equal(tags[0].getAttribute('data-variant'), 'success');
  delete global.document;
  delete global.window;
});

test('SegmentedControl droplet moves to the newly selected item and lens driver positions it', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  // Geometry stubs so blora-ui-glass.js can measure positions.
  const origCreate = document.createElement;
  document.createElement = (tag) => {
    const node = origCreate(tag);
    const isSegment = (n) => n.attrs && n.attrs['data-value'];
    node.getBoundingClientRect = function () {
      if (this.classList.contains('bui-segmented')) return { left: 100, top: 50, width: 240, height: 34 };
      const value = this.getAttribute && this.getAttribute('data-value');
      if (value === 'fast') return { left: 103, top: 53, width: 60, height: 28 };
      return { left: 163, top: 53, width: 60, height: 28 };
    };
    return node;
  };
  global.getComputedStyle = () => ({ borderTopLeftRadius: '999px' });
  const ui = require('./blora-ui.js');
  require('./blora-ui-glass.js');
  const container = document.createElement('div');
  const source = '$m = "fast"\ns = SegmentedControl($m, ["fast", "slow"])\nroot = Col([s])\n';
  const rt = ui.createRuntime({ uiId: 'glass-seg' });
  rt.mount(container, source);
  const glass = global.BloraUIGlass || (global.window && global.window.BloraUIGlass);
  glass.positionAllDroplets(container);

  let seg = findAll(container, n => n.classList.contains('bui-segmented'))[0];
  let drop = findAll(seg, n => n.classList.contains('bui-droplet'))[0];
  assert.equal(drop.style.translate, '3.0px 3.0px');

  // Select the second option; re-render rebuilds DOM and droplet follows.
  const second = findAll(seg, n => n.attrs && n.attrs['data-value'] === 'slow')[0];
  second.click();
  assert.equal(rt.sharedState().get('m'), 'slow');
  seg = findAll(container, n => n.classList.contains('bui-segmented'))[0];
  drop = findAll(seg, n => n.classList.contains('bui-droplet'))[0];
  assert.equal(drop.style.translate, '63.0px 3.0px');
  delete global.document;
  delete global.window;
  delete global.getComputedStyle;
});

test('in-place reconciliation reuses the droplet node so the slide transition is not restarted', () => {
  const { document } = createFakeDom();
  global.document = document;
  global.window = { open() {} };
  global.getComputedStyle = () => ({ borderTopLeftRadius: '999px' });
  const ui = require('./blora-ui.js');
  require('./blora-ui-glass.js');
  const container = document.createElement('div');
  const source = '$m = "fast"\n$s = 20\ns = SegmentedControl($m, ["fast", "slow"])\nv = Slider($s, 0, 100, 1, "音量")\nroot = Col([s, v])\n';
  const rt = ui.createRuntime({ uiId: 'reconcile-1' });
  rt.mount(container, source);
  const findAll = (root, pred, out = []) => {
    if (pred(root)) out.push(root);
    for (const c of root.children || []) findAll(c, pred, out);
    return out;
  };
  const seg = findAll(container, n => n.classList.contains('bui-segmented'))[0];
  const drop = findAll(seg, n => n.classList.contains('bui-droplet'))[0];
  const slider = container.querySelectorAll('[data-ui-binding]')[1];
  // Open popover-like local UI state simulation: mark droplet custom style sentinel via style.
  const slow = findAll(seg, n => n.attrs && n.attrs['data-value'] === 'slow')[0];
  slow.click();
  assert.equal(rt.sharedState().get('m'), 'slow');
  const segAfter = findAll(container, n => n.classList.contains('bui-segmented'))[0];
  const dropAfter = findAll(segAfter, n => n.classList.contains('bui-droplet'))[0];
  assert.equal(segAfter, seg, 'segmented rail node must be reused');
  assert.equal(dropAfter, drop, 'droplet node must be reused so CSS transition runs');
  assert.equal(dropAfter.getAttribute('style') !== null || typeof dropAfter.style.translate === 'string', true);
  // Slider thumb element must also survive a segmented change while dragging.
  const sliderAfter = container.querySelectorAll('[data-ui-binding]')[1];
  assert.equal(sliderAfter, slider, 'slider input node must be reused');
  delete global.document;
  delete global.window;
  delete global.getComputedStyle;
});
