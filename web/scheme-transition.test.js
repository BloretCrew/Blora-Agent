// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const { createSchemeTransition, resolvedScheme, DURATION_MS } = require('./scheme-transition.js');

function makeRoot(initialScheme = 'light') {
  const attrs = new Map([['data-blora-color-scheme', initialScheme]]);
  const classes = new Set([initialScheme]);
  const listeners = [];
  const root = {
    style: { colorScheme: initialScheme },
    classList: {
      add: (...cs) => cs.forEach(c => classes.add(c)),
      remove: (...cs) => cs.forEach(c => classes.delete(c)),
      contains: (c) => classes.has(c),
      toggle: (c, on) => { if (on) classes.add(c); else classes.delete(c); },
    },
    getAttribute: (k) => (attrs.has(k) ? attrs.get(k) : null),
    setAttribute: (k, v) => { attrs.set(k, String(v)); },
    removeAttribute: (k) => { attrs.delete(k); },
  };
  return { root, classes, attrs, listeners };
}

function makeEnv(initialScheme = 'light', withViewTransition = true) {
  const state = makeRoot(initialScheme);
  const storage = new Map();
  const vtCalls = [];
  let pending = null;
  const doc = {
    documentElement: state.root,
    readyState: 'complete',
    querySelectorAll: () => [],
    addEventListener: () => {},
    startViewTransition: withViewTransition
      ? (cb) => {
        const record = { committed: false, finishedHandlers: [], skipped: false };
        record.runCallback = () => { cb(); record.committed = true; };
        vtCalls.push(record);
        pending = record;
        return {
          ready: Promise.resolve(),
          finished: new Promise((resolve) => { record.finish = resolve; }),
          skipTransition() { record.skipped = true; },
        };
      }
      : undefined,
  };
  class FakeMutationObserver {
    constructor(cb) {
      this.cb = cb;
      this.disconnected = false;
      state.listeners.push((records) => { if (!this.disconnected) this.cb(records || []); });
    }
    observe() {}
    disconnect() { this.disconnected = true; }
    takeRecords() { return []; }
  }
  const win = {
    MutationObserver: FakeMutationObserver,
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => { storage.set(k, String(v)); },
    },
    matchMedia: () => ({ matches: false }),
  };
  return { doc, win, root: state.root, classes: state.classes, storage, vtCalls, notify: (records) => state.listeners.forEach(fn => fn(records)) };
}

test('external attribute change runs a view transition and persists the scheme', () => {
  const env = makeEnv('light');
  const ctrl = createSchemeTransition(env.doc, env.win);
  ctrl.start();
  assert.equal(ctrl.getScheme(), 'light');

  env.root.setAttribute('data-blora-color-scheme', 'dark');
  env.notify();
  assert.equal(env.vtCalls.length, 1, 'one view transition started');
  const active = env.vtCalls[0];
  assert.equal(active.committed, false, 'commit deferred to view transition callback');
  active.runCallback();
  assert.equal(env.root.getAttribute('data-blora-color-scheme'), 'dark');
  assert.equal(env.root.getAttribute('data-theme'), 'dark');
  assert.ok(env.classes.has('dark') && !env.classes.has('light'));
  assert.equal(env.storage.get('blora-color-scheme'), 'dark');
});

test('external attribute change without startViewTransition applies immediately', () => {
  const env = makeEnv('dark', false);
  const ctrl = createSchemeTransition(env.doc, env.win);
  ctrl.start();
  env.root.setAttribute('data-blora-color-scheme', 'light');
  env.notify();
  assert.equal(ctrl.getScheme(), 'light');
  assert.equal(env.root.getAttribute('data-theme'), 'light');
  assert.equal(env.storage.get('blora-color-scheme'), 'light');
});

test('setScheme deduplicates matching target and uses transitions for real changes', () => {
  const env = makeEnv('light');
  const ctrl = createSchemeTransition(env.doc, env.win);
  ctrl.start();
  ctrl.setScheme('light');
  assert.equal(env.vtCalls.length, 0, 'same scheme does not start a transition');
  ctrl.setScheme('dark');
  assert.equal(env.vtCalls.length, 1);
});

test('class-only dark toggle from external code switches despite stale data attribute', () => {
  const env = makeEnv('light');
  const ctrl = createSchemeTransition(env.doc, env.win);
  ctrl.start();
  env.root.classList.remove('light');
  env.root.classList.add('dark');
  env.notify([{ attributeName: 'class' }]);
  assert.equal(env.vtCalls.length, 1);
  env.vtCalls[0].runCallback();
  assert.equal(env.root.getAttribute('data-blora-color-scheme'), 'dark');
  assert.equal(env.root.getAttribute('data-theme'), 'dark');
});

test('resolvedScheme prefers data-blora-color-scheme then falls back to class and data-theme', () => {
  const { root } = makeRoot('light');
  assert.equal(resolvedScheme(root), 'light');
  root.setAttribute('data-blora-color-scheme', 'dark');
  assert.equal(resolvedScheme(root), 'dark');
  root.removeAttribute('data-blora-color-scheme');
  root.classList.add('dark');
  assert.equal(resolvedScheme(root), 'dark');
  root.classList.remove('dark');
  root.classList.add('light');
  assert.equal(resolvedScheme(root), 'light');
});

test('transition duration constant stays aligned with the CSS fade keyframes', () => {
  assert.equal(DURATION_MS, 360);
});
