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
      this.style = {};
      this.dataset = {};
      this.listeners = {};
      this._text = '';
      this.classList = {
        _set: new Set(),
        add: (...names) => names.forEach(n => this.classList._set.add(n)),
        remove: (...names) => names.forEach(n => this.classList._set.delete(n)),
        toggle: (n) => (this.classList._set.has(n) ? this.classList._set.delete(n) : this.classList._set.add(n)),
        contains: (n) => this.classList._set.has(n),
      };
    }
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
    replaceChildren(...nodes) {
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
      const walk = (node) => {
        for (const child of node.children) {
          const m = /^\[data-ui-binding\]$/.exec(selector);
          if (m && child.dataset && child.dataset.uiBinding !== undefined) out.push(child);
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
