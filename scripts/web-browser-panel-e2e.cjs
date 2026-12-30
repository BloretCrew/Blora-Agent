#!/usr/bin/env node
'use strict';

// End-to-end check for the Web browser panel using a raw Chrome DevTools
// Protocol connection (no Playwright dependency).
//
// Required environment:
//   BLORA_URL   Blora Web UI origin (default http://127.0.0.1:18787)
//   CDP_URL     Chrome remote debugging origin (default http://127.0.0.1:9222)
//   FIXTURE_URL URL of tests/fixtures/page.html (default http://127.0.0.1:18888/page.html)
//   SCREENSHOT  optional PNG output path

const fs = require('node:fs');
const assert = require('node:assert/strict');

const BLORA_URL = process.env.BLORA_URL || 'http://127.0.0.1:18787';
const CDP_URL = (process.env.CDP_URL || 'http://127.0.0.1:9222').replace(/\/$/, '');
const FIXTURE_URL = process.env.FIXTURE_URL || 'http://127.0.0.1:18888/page.html';
const SCREENSHOT = process.env.SCREENSHOT || '';

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

class Cdp {
  constructor(url) {
    this.url = url;
    this.nextId = 1;
    this.pending = new Map();
    this.events = [];
    this.ready = new Promise((resolve, reject) => {
      this.ws = new WebSocket(url);
      this.ws.onopen = resolve;
      this.ws.onerror = reject;
      this.ws.onmessage = event => {
        let message;
        try { message = JSON.parse(event.data); } catch (_) { return; }
        if (message.id && this.pending.has(message.id)) {
          const { resolve, reject } = this.pending.get(message.id);
          this.pending.delete(message.id);
          if (message.error) reject(new Error(`${message.error.message || 'CDP error'}`));
          else resolve(message.result || {});
        } else {
          this.events.push(message);
        }
      };
    });
  }
  async send(method, params = {}, sessionId) {
    await this.ready;
    const id = this.nextId++;
    const payload = { id, method, params };
    if (sessionId) payload.sessionId = sessionId;
    const promise = new Promise((resolve, reject) => this.pending.set(id, { resolve, reject }));
    this.ws.send(JSON.stringify(payload));
    return promise;
  }
  close() { try { this.ws.close(); } catch (_) {} }
}

async function evaluate(cdp, sessionId, expression) {
  const result = await cdp.send('Runtime.evaluate', {
    expression, returnByValue: true, awaitPromise: true, userGesture: true,
  }, sessionId);
  if (result.exceptionDetails) {
    throw new Error(result.exceptionDetails.exception?.description || result.exceptionDetails.text || 'evaluate failed');
  }
  return result.result?.value;
}

async function waitFor(cdp, sessionId, expression, timeout = 30000) {
  const deadline = Date.now() + timeout;
  let last;
  while (Date.now() < deadline) {
    try {
      last = await evaluate(cdp, sessionId, expression);
      if (last) return last;
    } catch (error) {
      last = error.message;
    }
    await sleep(150);
  }
  throw new Error(`timed out waiting for: ${expression} (last=${JSON.stringify(last)})`);
}

async function mouse(cdp, sessionId, type, x, y, extra = {}) {
  await cdp.send('Input.dispatchMouseEvent', {
    type, x, y, button: 'left', buttons: type === 'mousePressed' || type === 'mouseMoved' ? 1 : 0,
    clickCount: 1, ...extra,
  }, sessionId);
}

async function clickAt(cdp, sessionId, x, y) {
  await mouse(cdp, sessionId, 'mouseMoved', x, y, { buttons: 0 });
  await mouse(cdp, sessionId, 'mousePressed', x, y);
  await mouse(cdp, sessionId, 'mouseReleased', x, y, { buttons: 0 });
}

async function main() {
  const version = await (await fetch(`${CDP_URL}/json/version`)).json();
  const cdp = new Cdp(version.webSocketDebuggerUrl);
  try {
    const target = await cdp.send('Target.createTarget', { url: BLORA_URL });
    const attached = await cdp.send('Target.attachToTarget', { targetId: target.targetId, flatten: true });
    const sessionId = attached.sessionId;
    await cdp.send('Page.enable', {}, sessionId);
    await cdp.send('Runtime.enable', {}, sessionId);
    await cdp.send('Page.navigate', { url: BLORA_URL }, sessionId);
    await waitFor(cdp, sessionId, 'document.readyState === "complete"');
    await waitFor(cdp, sessionId, '!!document.querySelector("#baHistoryList .chat-row, #baHistoryList .ba-history__item")');

    // Open the pre-created session in the local history list.
    const opened = await evaluate(cdp, sessionId, `(async () => {
      const rows = [...document.querySelectorAll('#baHistoryList .chat-row, #baHistoryList .ba-history__item')];
      const row = rows.find(item => item.dataset.session) || rows[0];
      if (!row) return 'no-row';
      row.click();
      return row.dataset.session || 'clicked';
    })()`);
    assert.notEqual(opened, 'no-row', 'no session row in history');
    await waitFor(cdp, sessionId, '!document.getElementById("baRightToggle")?.hidden', 20000);

    // Open the right panel and select the browser pane.
    await evaluate(cdp, sessionId, `(() => { const panel = document.getElementById('baRightPanel'); if (panel.hidden) document.getElementById('baRightToggle').click(); })()`);
    await waitFor(cdp, sessionId, '!document.getElementById("baRightPanel")?.hidden');
    await evaluate(cdp, sessionId, `(() => {
      const select = document.getElementById('baRpAdd');
      select.value = 'browser';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    })()`);
    await waitFor(cdp, sessionId, '!!document.querySelector(".ba-br .ba-br-url")');

    // Navigate the embedded browser to the fixture page.
    await evaluate(cdp, sessionId, `(() => {
      const input = document.querySelector('.ba-br-url');
      input.value = ${JSON.stringify(FIXTURE_URL)};
      input.closest('form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    })()`);
    await waitFor(cdp, sessionId, '(() => { const c = document.querySelector(".ba-br-frame"); return c && c.width > 0 && c.height > 0 && document.querySelector(".ba-br-empty").hidden; })()', 30000);
    await sleep(500);

    // Switch to select mode and select the "Log in" button (fixture viewport coords).
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-modes [data-mode="select"]').click()`);
    const canvas = await evaluate(cdp, sessionId, `(() => {
      const r = document.querySelector('.ba-br-frame').getBoundingClientRect();
      return { left: r.left, top: r.top, width: r.width, height: r.height };
    })()`);
    const buttonX = canvas.left + (84 / 1280) * canvas.width;
    const buttonY = canvas.top + (278 / 800) * canvas.height;
    await clickAt(cdp, sessionId, buttonX, buttonY);
    await waitFor(cdp, sessionId, '!!document.querySelector(".ba-br-selection:not([hidden])")', 15000);
    const label = await evaluate(cdp, sessionId, 'document.querySelector(".ba-br-selection-label").textContent');
    assert.match(label, /button/);

    // Drag the south-east resize handle.
    const handle = await evaluate(cdp, sessionId, `(() => {
      const h = document.querySelector('.ba-br-handle--se');
      const r = h.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    })()`);
    await mouse(cdp, sessionId, 'mouseMoved', handle.x, handle.y, { buttons: 0 });
    await mouse(cdp, sessionId, 'mousePressed', handle.x, handle.y);
    await sleep(80);
    const steps = [];
    for (let step = 1; step <= 4; step += 1) {
      await mouse(cdp, sessionId, 'mouseMoved', handle.x + step * 10, handle.y + step * 5);
      await sleep(30);
      steps.push(await evaluate(cdp, sessionId, `(()=>{const r=document.querySelector('.ba-br-selection').getBoundingClientRect(); return [Math.round(r.width), Math.round(r.height)];})()`));
    }
    await mouse(cdp, sessionId, 'mouseReleased', handle.x + 40, handle.y + 20, { buttons: 0 });
    await waitFor(cdp, sessionId, '!!document.querySelector(".ba-br-op")', 15000);
    const opText = await evaluate(cdp, sessionId, 'document.querySelector(".ba-br-op-title").textContent');
    assert.match(opText, /尺寸/);

    if (SCREENSHOT) {
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }, sessionId);
      fs.writeFileSync(SCREENSHOT, Buffer.from(shot.data, 'base64'));
    }

    // Focus mode reveals the inspector with attribute and class editing.
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-toolbar button[title="展开/还原"]').click()`);
    await waitFor(cdp, sessionId, 'document.body.classList.contains("ba-br-focus")', 10000);
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-tabs [data-tab="element"]').click()`);
    await waitFor(cdp, sessionId, '!!document.querySelector(".ba-br-attr-row")', 10000);
    const inspectorText = await evaluate(cdp, sessionId, `document.querySelector('.ba-br-inspector').textContent`);
    assert.match(inspectorText, /Class/);
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-toolbar button[title="展开/还原"]').click()`);
    await waitFor(cdp, sessionId, '!document.body.classList.contains("ba-br-focus")', 10000);

    // Console diagnostics tab shows page logs, errors, and performance summary.
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-dock-tabs [data-tab="console"]').click()`);
    await waitFor(cdp, sessionId, '!!document.querySelector(".ba-br-console-row")', 15000);
    const consoleText = await evaluate(cdp, sessionId, `[...document.querySelectorAll('.ba-br-console-row')].map(row => row.textContent).join(' | ')`);
    assert.match(consoleText, /fixture-loaded|404/);
    const perfText = await evaluate(cdp, sessionId, `document.querySelector('.ba-br-perf')?.textContent || ''`);
    assert.ok(perfText.length > 0, 'performance summary missing');

    // Multi-tab bar: create a tab, switch back, close the extra tab.
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-tab-add').click()`);
    await waitFor(cdp, sessionId, 'document.querySelectorAll(".ba-br-tab").length === 2', 15000);
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-tab:not(.is-active) .ba-br-tab-main').click()`);
    await waitFor(cdp, sessionId, `document.querySelector('.ba-br-tab.is-active .ba-br-tab-main')?.textContent.includes('Fixture')`, 15000);
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-tab:not(.is-active) .ba-br-tab-close').click()`);
    await waitFor(cdp, sessionId, 'document.querySelectorAll(".ba-br-tab").length === 1', 15000);

    // Send the draft edit bundle to the agent (message delivery may fail without a model).
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-send').click()`);
    await waitFor(cdp, sessionId, '!document.querySelector(".ba-br-send-sheet")?.hidden');
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-sheet-actions .ba-br-send').click()`);
    await evaluate(cdp, sessionId, `document.querySelector('.ba-br-dock-tabs [data-tab="changes"]').click()`);
    await waitFor(cdp, sessionId, '!!document.querySelector(".ba-br-chip[data-status=\\"sent\\"]")', 15000);

    console.log(JSON.stringify({
      ok: true,
      selected: label,
      edit: opText,
      screenshot: SCREENSHOT || null,
    }, null, 2));
  } finally {
    cdp.close();
  }
}

main().catch(error => {
  console.error(error.stack || error.message || String(error));
  process.exit(1);
});
