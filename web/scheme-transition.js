// SPDX-License-Identifier: GPL-3.0-or-later
// Smooth light/dark scheme cross-fade for the Web UI.
(function (global) {
  'use strict';

  const DURATION_MS = 360;
  const SCHEME_ATTRS = ['data-blora-color-scheme', 'data-theme', 'class'];
  const THEME_STORAGE_KEY = 'blora-color-scheme';
  const REDUCE_MOTION_KEY = 'blora-reduce-motion';

  function resolvedScheme(root) {
    const explicit = root.getAttribute('data-blora-color-scheme');
    if (explicit === 'dark') return 'dark';
    if (explicit === 'light') return 'light';
    if (root.classList.contains('dark')) return 'dark';
    if (root.classList.contains('light')) return 'light';
    if (root.getAttribute('data-theme') === 'dark') return 'dark';
    return 'light';
  }

  function motionReduced(root, win) {
    if (root.getAttribute('data-reduce-motion') === 'true') return true;
    try {
      if (win.localStorage && win.localStorage.getItem(REDUCE_MOTION_KEY) === 'true') return true;
    } catch (_) {}
    if (typeof win.matchMedia === 'function' && win.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      return true;
    }
    return false;
  }

  function createSchemeTransition(doc, win) {
    const root = doc.documentElement;
    let applied = resolvedScheme(root);
    let applying = false;
    let observer = null;
    let activeTransition = null;
    let started = false;
    let desired = null;

    function drainOwnRecords() {
      if (observer) observer.takeRecords();
    }

    function snapshotState(scheme) {
      return {
        scheme: scheme,
        bloraScheme: root.getAttribute('data-blora-color-scheme'),
        themeAttr: root.getAttribute('data-theme'),
        rootColorScheme: root.style.colorScheme,
        hadLight: root.classList.contains('light'),
        hadDark: root.classList.contains('dark'),
      };
    }

    function restoreState(state) {
      applying = true;
      try {
        if (state.bloraScheme === null) root.removeAttribute('data-blora-color-scheme');
        else root.setAttribute('data-blora-color-scheme', state.bloraScheme);
        if (state.themeAttr === null) root.removeAttribute('data-theme');
        else root.setAttribute('data-theme', state.themeAttr);
        root.style.colorScheme = state.rootColorScheme;
        root.classList.toggle('light', state.hadLight);
        root.classList.toggle('dark', state.hadDark);
      } finally {
        applying = false;
        drainOwnRecords();
      }
    }

    function commitScheme(scheme, persist) {
      applying = true;
      try {
        applied = scheme;
        root.setAttribute('data-blora-color-scheme', scheme);
        root.setAttribute('data-theme', scheme);
        root.style.colorScheme = scheme;
        root.classList.remove('dark', 'light');
        root.classList.add(scheme);
      } finally {
        applying = false;
        drainOwnRecords();
      }
      if (persist !== false) {
        try {
          if (win.localStorage) win.localStorage.setItem(THEME_STORAGE_KEY, scheme);
        } catch (_) {}
      }
      const metas = doc.querySelectorAll('meta[name="theme-color"]');
      for (let i = 0; metas && i < metas.length; i++) {
        if (!metas[i].hasAttribute('media')) {
          metas[i].setAttribute('content', scheme === 'dark' ? '#121318' : '#f2f3f5');
        }
      }
    }

    function applyImmediately(target) {
      desired = null;
      commitScheme(target, true);
    }

    function transitionTo(target, fromState) {
      // A view transition is already running. Queue the newest target and let
      // it finish (or be superseded right after ready) so snapshots never
      // capture a half-reverted DOM state.
      if (activeTransition) {
        desired = target;
        return;
      }

      if (motionReduced(root, win) || typeof doc.startViewTransition !== 'function') {
        applyImmediately(target);
        return;
      }

      restoreState(fromState);

      let vt;
      try {
        vt = doc.startViewTransition(() => {
          desired = null;
          commitScheme(target, true);
        });
      } catch (_) {
        applyImmediately(target);
        return;
      }
      activeTransition = vt;
      root.setAttribute('data-scheme-transitioning', 'true');

      const clear = () => {
        if (activeTransition !== vt) return;
        activeTransition = null;
        root.removeAttribute('data-scheme-transitioning');
        applied = resolvedScheme(root);
        const next = desired;
        desired = null;
        if (next && next !== applied) {
          transitionTo(next, snapshotState(applied));
        }
      };
      if (vt.ready && typeof vt.ready.then === 'function') {
        vt.ready.then(null, function () {});
      }
      if (vt.finished && typeof vt.finished.then === 'function') {
        vt.finished.then(clear, clear);
      } else {
        setTimeout(clear, DURATION_MS + 100);
      }
    }

    function schemeFromRecord(record) {
      const attr = record && record.attributeName;
      if (attr === 'class') {
        if (root.classList.contains('dark') && !root.classList.contains('light')) return 'dark';
        if (root.classList.contains('light') && !root.classList.contains('dark')) return 'light';
        return null;
      }
      if (attr === 'data-blora-color-scheme' || attr === 'data-theme') {
        const value = root.getAttribute(attr);
        if (value === 'dark' || value === 'light') return value;
      }
      return null;
    }

    function onMutations(records) {
      if (!started || applying) return;

      let current = null;
      for (let i = records && records.length ? records.length - 1 : -1; i >= 0; i--) {
        current = schemeFromRecord(records[i]);
        if (current) break;
      }
      if (!current) current = resolvedScheme(root);
      if (activeTransition) {
        // External actor changed the attribute during an active transition.
        if (current !== applied) {
          desired = current;
        }
        return;
      }
      if (current === applied) {
        if (root.getAttribute('data-blora-color-scheme') !== applied
          || root.getAttribute('data-theme') !== applied
          || !root.classList.contains(applied)) {
          commitScheme(applied, false);
        }
        return;
      }
      const fromState = snapshotState(applied);
      desired = null;
      transitionTo(current, fromState);
    }

    function start() {
      if (started) return;
      applied = resolvedScheme(root);
      if (root.getAttribute('data-blora-color-scheme') !== applied
        || root.getAttribute('data-theme') !== applied) {
        commitScheme(applied, false);
      }
      if (typeof win.MutationObserver === 'function') {
        observer = new win.MutationObserver(onMutations);
        observer.observe(root, { attributes: true, attributeFilter: SCHEME_ATTRS });
      }
      started = true;
    }

    function setScheme(next, persist) {
      const scheme = next === 'dark' ? 'dark' : 'light';
      if (scheme === applied && resolvedScheme(root) === applied && !activeTransition) {
        commitScheme(applied, persist !== false);
        return;
      }
      const fromState = snapshotState(applied);
      desired = null;
      transitionTo(scheme, fromState);
    }

    return {
      start: start,
      setScheme: setScheme,
      getScheme: function () { return applied; },
      stop: function () {
        if (observer) { observer.disconnect(); observer = null; }
        started = false;
      },
    };
  }

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      DURATION_MS: DURATION_MS,
      resolvedScheme: resolvedScheme,
      motionReduced: motionReduced,
      createSchemeTransition: createSchemeTransition,
    };
  }

  if (typeof document !== 'undefined' && typeof window !== 'undefined' && !global.__bloraSchemeTransition) {
    const controller = createSchemeTransition(document, window);
    global.__bloraSchemeTransition = controller;
    controller.start();
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', () => controller.start(), { once: true });
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
