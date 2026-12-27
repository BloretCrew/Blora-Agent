'use strict';

// Behavioral checks for `/connect` in the daemon-embedded Web UI (web/blora-agent.js):
// - `/connect` runs the connection center even while a run is streaming and is listed in `/help`
// - model OAuth device flow sends snake_case bodies, polls until authorized and refreshes models/connectors
// - API Key setup reports plain-text ApiError bodies without JSON parsing failures
// - remote connector pairing/reconnect/unpair call `/api/connector/*` and keep form state clean
// - closing the dialog cancels OAuth polling and background timers

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const agentSource = fs.readFileSync(path.join(root, 'web/blora-agent.js'), 'utf8');
const indexHtml = fs.readFileSync(path.join(root, 'web/index.html'), 'utf8');
const agentCss = fs.readFileSync(path.join(root, 'web/blora-agent.css'), 'utf8');

function escapeHtml(value) {
  return String(value ?? '').replace(/[&<>"']/g, ch => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[ch]));
}

const VOID_TAGS = new Set(['input', 'br', 'hr', 'img', 'meta', 'link']);

function decodeAttr(value) {
  return value.replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&');
}

function camelData(name) {
  return name.slice(5).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
}

class FakeElement {
  constructor(tagName, documentRef) {
    this.tagName = String(tagName || 'div').toLowerCase();
    this.ownerDocument = documentRef;
    this.children = [];
    this.parent = null;
    this.attrs = {};
    this.dataset = {};
    this.style = { setProperty() {} };
    this.listeners = {};
    this.hidden = false;
    this.disabled = false;
    this.value = '';
    this.isConnected = true;
    this.classList = {
      add: () => {},
      remove: () => {},
      toggle: () => false,
      contains: () => false,
    };
    this._classes = new Set();
  }

  get className() { return [...this._classes].join(' '); }
  set className(value) { this._classes = new Set(String(value || '').split(/\s+/).filter(Boolean)); }

  _applyAttr(name, rawValue) {
    const value = rawValue === undefined ? '' : decodeAttr(rawValue);
    if (name === 'hidden') this.hidden = true;
    else if (name === 'disabled') this.disabled = true;
    else if (name === 'value') this.value = value;
    else if (name === 'class') {
      this._classes = new Set(value.split(/\s+/).filter(Boolean));
    } else if (name.startsWith('data-')) {
      this.dataset[camelData(name)] = value;
    }
    this.attrs[name] = value;
  }

  _append(node) {
    node.parent = this;
    node.ownerDocument = this.ownerDocument;
    node.isConnected = true;
    this.children.push(node);
  }

  appendChild(node) { this._append(node); return node; }

  set innerHTML(html) {
    this.children = [];
    const source = String(html || '');
    const tokens = source.match(/<\/[^>]+>|<[a-zA-Z][^>]*>|[^<]+/g) || [];
    const stack = [this];
    for (const token of tokens) {
      const parent = stack[stack.length - 1];
      if (token.startsWith('</')) {
        if (stack.length > 1) stack.pop();
      } else if (token.startsWith('<')) {
        const tagMatch = /^<([a-zA-Z0-9-]+)/.exec(token);
        if (!tagMatch) continue;
        const el = new FakeElement(tagMatch[1], this.ownerDocument);
        const attrSource = token.slice(tagMatch[0].length, token.endsWith('/>') ? -2 : -1);
        const attrRe = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g;
        let match;
        while ((match = attrRe.exec(attrSource))) {
          el._applyAttr(match[1].toLowerCase(), match[2] ?? match[3] ?? match[4]);
        }
        parent._append(el);
        if (!VOID_TAGS.has(el.tagName) && !token.endsWith('/>')) stack.push(el);
      } else {
        const text = new FakeElement('#text', this.ownerDocument);
        text._text = decodeAttr(token);
        text.isText = true;
        parent._append(text);
      }
    }
  }

  get innerHTML() { return this.children.map(node => serializeNode(node)).join(''); }

  set textContent(value) {
    this.children = [];
    if (value !== '') {
      const text = new FakeElement('#text', this.ownerDocument);
      text._text = String(value);
      text.isText = true;
      this._append(text);
    }
  }

  get textContent() {
    return this.children.map(child => child.isText ? child._text : child.textContent).join('');
  }

  matches(selector) {
    if (!selector) return false;
    const attrMatch = /^\[([a-zA-Z0-9-]+)(?:="([^"]*)")?\]$/.exec(selector);
    if (attrMatch) {
      if (!(attrMatch[1] in this.attrs) && !(attrMatch[1].startsWith('data-') && camelData(attrMatch[1]) in this.dataset)) return false;
      return attrMatch[2] === undefined || (this.attrs[attrMatch[1]] ?? '') === attrMatch[2];
    }
    if (selector.startsWith('.')) return this._classes.has(selector.slice(1));
    return this.tagName === selector.toLowerCase();
  }

  closest(selector) {
    let node = this;
    while (node && node.tagName) {
      if (node.matches(selector)) return node;
      node = node.parent;
    }
    return null;
  }

  querySelectorAll(selector) {
    const out = [];
    const visit = node => {
      for (const child of node.children) {
        if (child.isText) continue;
        if (child.matches(selector)) out.push(child);
        visit(child);
      }
    };
    visit(this);
    return out;
  }

  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }

  addEventListener(type, fn) {
    (this.listeners[type] ||= []).push(fn);
  }

  removeEventListener(type, fn) {
    this.listeners[type] = (this.listeners[type] || []).filter(item => item !== fn);
  }

  dispatchEvent(event) {
    event.target ||= this;
    const path = [];
    let node = this;
    while (node) { path.push(node); node = node.parent; }
    for (const current of path) {
      if (event.__stopped) break;
      event.currentTarget = current;
      for (const fn of [...(current.listeners[event.type] || [])]) fn(event);
    }
    return !event.defaultPrevented;
  }

  focus() { this.ownerDocument.activeElement = this; }

  select() {}

  setAttribute(name, value) { this._applyAttr(name, String(value)); }

  remove() {
    if (this.parent) this.parent.children = this.parent.children.filter(child => child !== this);
    this.parent = null;
    this.isConnected = false;
  }

  click() {
    this.dispatchEvent({ type: 'click', target: this, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, stopImmediatePropagation() {} });
  }

  close() {
    this.open = false;
    this.dispatchEvent({ type: 'blora-close', target: this, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } });
  }
}

function serializeNode(node) {
  if (node.isText) return escapeHtml(node._text);
  const attrs = Object.entries(node.attrs)
    .filter(([name]) => !(name === 'hidden' && !node.hidden))
    .map(([name, value]) => name === 'value' && node.tagName === 'input'
      ? ` value="${escapeHtml(node.value)}"`
      : value === '' ? ` ${name}` : ` ${name}="${escapeHtml(value)}"`)
    .join('');
  return `<${node.tagName}${attrs}>${VOID_TAGS.has(node.tagName) ? '' : `${node.innerHTML}</${node.tagName}>`}`;
}

function createClock() {
  let now = 1_000_000;
  let nextId = 1;
  const timeouts = new Map();
  const intervals = new Map();
  return {
    setTimeout(fn, ms = 0) {
      const id = nextId++;
      timeouts.set(id, { fn, at: now + Number(ms) });
      return id;
    },
    clearTimeout(id) { timeouts.delete(id); },
    setInterval(fn, ms = 0) {
      const id = nextId++;
      intervals.set(id, { fn, interval: Math.max(1, Number(ms)), next: now + Math.max(1, Number(ms)) });
      return id;
    },
    clearInterval(id) { intervals.delete(id); },
    pendingCount() { return timeouts.size + intervals.size; },
    async settle() {
      for (let i = 0; i < 20; i++) await new Promise(resolve => setImmediate(resolve));
    },
    async advance(ms) {
      const target = now + ms;
      for (let guard = 0; guard < 200; guard++) {
        let best = null;
        for (const [id, item] of timeouts) if (item.at <= target && (!best || item.at < best.at)) best = { id, kind: 'timeout', at: item.at, fn: item.fn };
        for (const [id, item] of intervals) if (item.next <= target && (!best || item.next < best.at)) best = { id, kind: 'interval', at: item.next };
        if (!best) break;
        now = best.at;
        if (best.kind === 'timeout') {
          const entry = timeouts.get(best.id);
          timeouts.delete(best.id);
          entry.fn();
        } else {
          const entry = intervals.get(best.id);
          if (entry) {
            entry.next = now + entry.interval;
            entry.fn();
          }
        }
        await this.settle();
      }
      now = target;
      await this.settle();
    },
  };
}

function makeHarness(routes = {}) {
  const clock = createClock();
  const byId = new Map();
  const document = {
    hidden: false,
    activeElement: null,
    body: null,
    getElementById: id => byId.get(id) || null,
    querySelector: () => null,
    querySelectorAll: () => [],
    addEventListener() {},
    execCommand: () => false,
    createElement: tag => new FakeElement(tag, document),
  };
  document.body = new FakeElement('body', document);
  document.body.isConnected = true;
  byId.set('baModel', new FakeElement('input', document));
  const storage = new Map();
  const clipboardWrites = [];
  const openedUrls = [];
  const requests = [];
  const respond = async (method, path, body) => {
    requests.push({ method, path, body });
    const handler = routes[`${method} ${path}`] || routes[`${method} ${path.split('?')[0]}`];
    if (handler) return handler(body);
    if (method === 'GET' && path === '/api/crewrouter/connection') {
      return Response.json({ connected: false, base_url: null, has_api_key: false });
    }
    if (method === 'GET' && path === '/api/connector/status') {
      return Response.json({ paired: false, state: 'unpaired', connected: false, configPath: '/tmp/connector.json' });
    }
    throw new Error(`unexpected request ${method} ${path}`);
  };
  const fetchMock = async (url, init = {}) => {
    const method = String(init.method || 'GET').toUpperCase();
    return respond(method, String(url), init.body ? JSON.parse(init.body) : undefined);
  };
  const modals = [];
  const confirmAnswers = [];
  const window = {
    addEventListener() {},
    removeEventListener() {},
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    customElements: { whenDefined: async () => {} },
    open: (url) => { openedUrls.push(url); },
    innerHeight: 900,
    innerWidth: 1280,
    app: { showToast() {} },
    location: { origin: 'http://127.0.0.1:8787' },
  };
  const sandbox = {
    window,
    document,
    Dom: { escapeHtml },
    t: value => value,
    Dialog: {
      showModal(options) {
        const el = new FakeElement('blora-dialog', document);
        const body = new FakeElement('div', document);
        body.innerHTML = options.content;
        el.appendChild(body);
        if (options.footer) {
          const footer = new FakeElement('div', document);
          footer.innerHTML = options.footer;
          el.appendChild(footer);
        }
        const modal = { options, element: el, close: value => el.close(value) };
        modals.push(modal);
        return modal;
      },
      confirm: async () => (confirmAnswers.length ? confirmAnswers.shift() : true),
    },
    fetch: fetchMock,
    navigator: { clipboard: { writeText: async value => { clipboardWrites.push(String(value)); } } },
    Blob,
    localStorage: { getItem: key => storage.get(key) ?? null, setItem: (k, v) => storage.set(k, String(v)), removeItem: k => storage.delete(k) },
    setTimeout: (fn, ms) => clock.setTimeout(fn, ms),
    clearTimeout: id => clock.clearTimeout(id),
    setInterval: (fn, ms) => clock.setInterval(fn, ms),
    clearInterval: id => clock.clearInterval(id),
    Response,
    URL,
    TextEncoder,
    TextDecoder,
    console,
    location: window.location,
  };
  sandbox.globalThis = sandbox;
  vm.runInContext(agentSource, vm.createContext(sandbox), { filename: 'blora-agent.js' });
  const page = window.BloraAgentPage;
  assert.ok(page, 'blora-agent.js must register window.BloraAgentPage');
  page.mode = 'chat';
  page.runLocation = 'local';
  page.messages = [];
  page.renderThread = () => {};
  page.startNew = async () => { page.localThreadId = null; page.localSession = null; page.activeId = null; page.messages = []; };
  page.csrfHeaders = async extra => extra;
  let loadedModels = 0;
  let loadedConnectors = 0;
  page.loadModels = async () => { loadedModels++; };
  page.loadConnectors = async () => { loadedConnectors++; return true; };
  page.loadHistory = async () => { page.historyLoads = (page.historyLoads || 0) + 1; };
  page.loadLocalThread = async id => {
    (page.loadedThreads ||= []).push(id);
    page.localThreadId = id;
    page.activeId = id;
    page.localSession = { threadId: id, daemonSessionId: id };
  };
  page.appendError = msg => { page.lastError = msg; };
  page.syncLocalPermission = value => { page.localPermission = value; };
  page.persistLocalPermission = async value => { page.localPermission = value; return true; };
  page.selectedPermission = () => page.localPermission || 'auto';
  page.openModelLibrary = async () => { page.modelLibraryOpened = (page.modelLibraryOpened || 0) + 1; };
  return {
    page,
    clock,
    requests,
    modals,
    confirmAnswers,
    clipboardWrites,
    openedUrls,
    document,
    byId,
    stats: () => ({ loadedModels, loadedConnectors }),
  };
}

function click(node) {
  assert.ok(node, 'click target must exist');
  node.dispatchEvent({ type: 'click', target: node, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, stopImmediatePropagation() {} });
}

async function submit(form) {
  form.dispatchEvent({ type: 'submit', target: form, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, stopImmediatePropagation() {} });
}

async function testConnectSlashAndHelp() {
  const h = makeHarness();
  h.page.streaming = true;
  await h.page.runLocalCommand('/help');
  assert.ok(h.page.messages.at(-1).content.includes('/connect'), '/help must mention /connect');

  await h.page.runLocalCommand('/connect');
  await h.clock.settle();
  assert.equal(h.modals.length, 1, '/connect must open the connection dialog');
  assert.equal(h.page.messages.some(m => m.role === 'system' && m.content.includes('暂不支持')), false,
    '/connect must not fall back to unsupported command while streaming');
  assert.ok(h.requests.some(r => r.path === '/api/crewrouter/connection' && r.method === 'GET'));
  assert.ok(h.requests.some(r => r.path === '/api/connector/status' && r.method === 'GET'));

  const modal = h.modals[0];
  assert.equal(clockPendingCleanly(h.clock, modal), true);
  modal.element.close('close');
  assert.equal(h.clock.pendingCount(), 0, 'closing dialog must clear star and status intervals');
}

function clockPendingCleanly(clock, modal) {
  void modal;
  // Star interval + remote status interval are active while open, none after close.
  return clock.pendingCount() === 2;
}

async function testOAuthLoginFlow() {
  const device = {
    device_code: 'dev-secret',
    user_code: 'ABCD-EFGH',
    verification_uri: 'https://cr.example.com/device',
    verification_uri_complete: 'https://cr.example.com/device?code=ABCD-EFGH',
    expires_in: 600,
    interval: 2,
  };
  let pollCount = 0;
  const h = makeHarness({
    'POST /api/crewrouter/oauth/device': async (body) => {
      assert.deepEqual(Object.keys(body), ['base_url']);
      return Response.json(device);
    },
    'POST /api/crewrouter/oauth/poll': async (body) => {
      assert.equal(body.base_url, 'https://cr.example.com');
      assert.equal(body.device.device_code, 'dev-secret');
      pollCount++;
      if (pollCount < 2) return Response.json({ status: 'pending' });
      return Response.json({ status: 'authorized', connector: 'connecting', connector_error: null });
    },
    'GET /api/crewrouter/connection': async () => Response.json({ connected: true, base_url: 'https://cr.example.com', has_api_key: false, key_id: null }),
  });
  await h.page.runLocalCommand('/connect login');
  await h.clock.settle();
  const el = h.modals[0].element;
  const form = el.querySelector('[data-oauth-form]');
  assert.ok(form, '/connect login must open OAuth panel');
  form.querySelector('[data-oauth-server]').value = 'https://cr.example.com/';
  await submit(form);
  await h.clock.settle();
  assert.ok(el.textContent.includes('ABCD-EFGH'), 'dialog must display the user code');
  assert.equal(pollCount, 0, 'poll waits for the device interval instead of hammering immediately');

  await h.clock.advance(2100);
  assert.equal(pollCount, 1);
  await h.clock.advance(2100);
  assert.equal(pollCount, 2);
  await h.clock.settle();

  const notice = el.querySelector('[data-connect-notice]');
  assert.equal(notice.hidden, false);
  assert.equal(notice.dataset.tone, 'success');
  assert.ok(notice.textContent.includes('CrewRouter 登录成功'));
  assert.ok(h.stats().loadedModels >= 1 && h.stats().loadedConnectors >= 1, 'login refreshes model list and connector selector');
  assert.ok(el.querySelector('[data-connect-model-status]').textContent.includes('已连接'));
  h.modals[0].element.close('close');
  assert.equal(h.clock.pendingCount(), 0, 'OAuth timers cleaned up on close');
}

async function testApiKeyPlainTextErrorAndSave() {
  let fail = true;
  const h = makeHarness({
    'POST /api/crewrouter/connection': async (body) => {
      assert.deepEqual(Object.keys(body).sort(), ['api_key', 'base_url']);
      if (fail) return new Response('无法将所提供的 API Key 安全关联到本人 Key', { status: 400 });
      return Response.json({ connected: true, base_url: body.base_url, has_api_key: true });
    },
  });
  await h.page.runLocalCommand('/connect');
  await h.clock.settle();
  const el = h.modals[0].element;
  click(el.querySelector('[data-act="model-key"]'));
  const form = el.querySelector('[data-apikey-form]');
  form.querySelector('[data-apikey-server]').value = 'https://api.cr.example.com';
  form.querySelector('[data-apikey-value]').value = 'cr-test-key';
  await submit(form);
  await h.clock.settle();
  const errorBox = el.querySelector('[data-apikey-error]');
  assert.equal(errorBox.hidden, false);
  assert.ok(errorBox.textContent.includes('无法将所提供的 API Key 安全关联到本人 Key'), 'plain-text ApiError body surfaces verbatim');

  fail = false;
  await submit(form);
  await h.clock.settle();
  const notice = el.querySelector('[data-connect-notice]');
  assert.equal(notice.dataset.tone, 'success');
  assert.ok(notice.textContent.includes('模型接入配置已保存'));
  h.modals[0].element.close('close');
  assert.equal(h.clock.pendingCount(), 0);
}

async function testRemotePairReconnectUnpair() {
  let paired = false;
  const h = makeHarness({
    'POST /api/connector/pair': async (body) => {
      assert.equal(body.server, 'https://cr.example.com');
      assert.equal(body.code, 'PAIR-123');
      assert.equal(body.name, undefined, 'blank name is omitted so daemon uses hostname');
      paired = true;
      return Response.json({ paired: true, state: 'connecting', connected: false, server: body.server, name: 'host-a', configPath: '/tmp/connector.json' });
    },
    'GET /api/connector/status': async () => Response.json(paired
      ? { paired: true, state: 'online', connected: true, server: 'https://cr.example.com', name: 'host-a', configPath: '/tmp/connector.json' }
      : { paired: false, state: 'unpaired', connected: false, configPath: '/tmp/connector.json' }),
    'POST /api/connector/reconnect': async () => Response.json({ paired: true, state: 'connecting', connected: false, configPath: '/tmp/connector.json' }),
    'DELETE /api/connector/pair': async () => {
      paired = false;
      return Response.json({ paired: false, state: 'unpaired', connected: false, configPath: '/tmp/connector.json' });
    },
  });
  await h.page.runLocalCommand('/connect pair');
  await h.clock.settle();
  const el = h.modals[0].element;
  const pairForm = el.querySelector('[data-pair-form]');
  assert.ok(pairForm, '/connect pair opens the pairing form');
  pairForm.querySelector('[data-pair-server]').value = 'https://cr.example.com';
  pairForm.querySelector('[data-pair-code]').value = ' PAIR-123 ';
  await submit(pairForm);
  await h.clock.settle();
  assert.equal(el.querySelector('[data-connect-remote-panel]').hidden, true);
  assert.equal(el.querySelector('[data-connect-remote-status]').textContent.includes('连接中'), true);

  await h.clock.advance(5100);
  assert.equal(el.querySelector('[data-connect-remote-status]').textContent.includes('在线'), true);

  await h.page.openConnectCenter();
  // Existing modal is reused while open (no duplicate modal).
  assert.equal(h.modals.length, 1);

  click(el.querySelector('[data-act="remote-reconnect"]'));
  await h.clock.settle();
  assert.ok(h.requests.some(r => r.path === '/api/connector/reconnect' && r.method === 'POST'));

  h.confirmAnswers.push(true);
  click(el.querySelector('[data-act="remote-unpair"]'));
  await h.clock.settle();
  assert.ok(h.requests.some(r => r.path === '/api/connector/pair' && r.method === 'DELETE'));
  assert.equal(el.querySelector('[data-connect-remote-status]').textContent.includes('未配对'), true);
  h.modals[0].close('close');
  assert.equal(h.clock.pendingCount(), 0);
}


async function testSlashHelpAliasesAndPermissions() {
  const h = makeHarness();
  await h.page.runLocalCommand('/help');
  const helpText = h.page.messages.at(-1).content;
  for (const cmd of ['/fork', '/compact', '/checkpoint', '/memory', '/git', '/plan', '/connect', '/export', '/usage']) {
    assert.ok(helpText.includes(cmd), `/help must list ${cmd}`);
  }
  await h.page.runLocalCommand('/help git');
  const filtered = h.page.messages.at(-1).content;
  assert.ok(filtered.includes('/git') && filtered.includes('/diff'));
  assert.ok(!filtered.includes('/fork'), '/help filter must exclude unrelated commands');

  await h.page.runLocalCommand('/id');
  assert.ok(h.page.messages.at(-1).content.includes('尚未打开会话'));
  h.page.localThreadId = 'ses_perm';
  h.page.localSession = { daemonSessionId: 'ses_perm' };

  await h.page.runLocalCommand('/permission');
  assert.ok(h.page.messages.at(-1).content.includes('当前运行权限'));

  await h.page.runLocalCommand('/plan');
  assert.ok(h.page.messages.at(-1).content.includes('plan'));
  assert.equal(h.page.localPermission, 'plan');

  await h.page.runLocalCommand('/plan off');
  assert.equal(h.page.localPermission, 'auto');

  h.confirmAnswers.push(true);
  await h.page.runLocalCommand('/yes');
  assert.equal(h.page.localPermission, 'bypassPermissions');

  await h.page.runLocalCommand('/no');
  assert.equal(h.page.localPermission, 'auto');

  // bare /model opens model library instead of failing
  h.page.models = [{ id: 'm1', name: 'Model One' }];
  h.page.modelLibraryDialog = null;
  h.page.mode = 'chat';
  await h.page.runLocalCommand('/model');
  assert.equal(h.page.modelLibraryOpened, 1);

  // /m alias switches model by name
  await h.page.runLocalCommand('/m Model');
  assert.equal(h.page.selectedModel(), 'm1');

  await h.page.runLocalCommand('/not-a-command');
  assert.ok(h.page.messages.at(-1).content.includes('未识别的命令'));
}

async function testSessionLifecycleCommands() {
  const sessionRows = [
    { id: 'ses_new', title: '重构网络层', status: 'active', workspace_path: '/repo/a', updated_at: '2026-12-27T09:00:00Z' },
    { id: 'ses_old', title: '修复样式', status: 'active', workspace_path: '/repo/b', updated_at: '2026-12-27T08:00:00Z' },
    { id: 'ses_arc', title: '旧归档', status: 'archived', workspace_path: '/repo/c', updated_at: '2026-12-26T08:00:00Z' },
  ];
  let compacted = false;
  const h = makeHarness({
    'GET /api/sessions': async () => Response.json(sessionRows),
    'POST /api/sessions/ses_new/fork': async () => Response.json({ id: 'ses_fork' }),
    'POST /api/sessions/ses_new/archive': async () => Response.json({ archived: 'ses_new' }),
    'POST /api/sessions/ses_arc/resume': async () => Response.json({ resumed: 'ses_arc' }),
    'POST /api/sessions/ses_new/compact': async () => {
      compacted = true;
      return Response.json({ summary: '摘要：完成了模型连接部分' });
    },
    'POST /api/sessions/ses_new/checkpoint': async (body) => {
      assert.deepEqual(body, { note: '上线前' });
      return Response.json({ id: 'ses_new' });
    },
    'GET /api/sessions/ses_new/context': async () => Response.json({
      session_id: 'ses_new', workspace_path: '/repo/a', last_sequence: 42,
      input_tokens: 1234, output_tokens: 567, permission_mode: 'auto', provider: 'cr', model: 'model-x',
    }),
    'GET /api/usage': async () => Response.json({ input_tokens: 1500, output_tokens: 700, cached_tokens: 200 }),
  });

  h.page.localThreadId = 'ses_new';
  h.page.localSession = { threadId: 'ses_new', daemonSessionId: 'ses_new' };

  await h.page.runLocalCommand('/checkpoint 上线前');
  assert.ok(h.page.messages.at(-1).content.includes('检查点已写入'));

  await h.page.runLocalCommand('/context');
  assert.ok(h.page.messages.at(-1).content.includes('1,234'));
  assert.ok(h.page.messages.at(-1).content.includes('/repo/a'));

  await h.page.runLocalCommand('/usage');
  assert.ok(h.page.messages.at(-1).content.includes('2,200'));

  await h.page.runLocalCommand('/fork');
  assert.equal(h.page.localThreadId, 'ses_fork', '/fork opens the forked session');
  assert.ok(h.page.messages.at(-1).content.includes('ses_fork'));

  h.page.localThreadId = 'ses_new';
  h.page.localSession = { threadId: 'ses_new', daemonSessionId: 'ses_new' };
  await h.page.runLocalCommand('/compact');
  assert.equal(compacted, true);
  assert.ok(h.page.messages.at(-1).content.includes('摘要：完成了模型连接部分'));

  await h.page.runLocalCommand('/goto 修复样式');
  assert.equal(h.page.localThreadId, 'ses_old', '/goto switches by title substring');

  await h.page.runLocalCommand('/next');
  assert.equal(h.page.localThreadId, 'ses_new', '/next moves to the next session in updated_at order');

  // /sessions opens a clickable picker
  await h.page.runLocalCommand('/ls-sessions');
  await h.clock.settle();
  const modal = h.modals.at(-1);
  const buttons = modal.element.querySelectorAll('[data-session-pick]');
  assert.equal(buttons.length, 2, 'archived sessions hidden from default picker');
  click(buttons[1]);
  await h.clock.settle();
  assert.equal(h.page.localThreadId, 'ses_old');

  await h.page.runLocalCommand('/resume ses_arc');
  assert.equal(h.page.localThreadId, 'ses_arc', '/resume restores archived session');

  h.page.localThreadId = 'ses_new';
  h.page.localSession = { threadId: 'ses_new', daemonSessionId: 'ses_new' };
  await h.page.runLocalCommand('/archive');
  assert.equal(h.page.localThreadId, null, '/archive clears active session via startNew');
  assert.ok(h.page.messages.at(-1).content.includes('已归档会话'));
}

async function testMemoryGitExtensionsAndExport() {
  const memories = [{ key: 'lang', value: '中文' }];
  let exportedUrl = 0;
  const origCreate = URL.createObjectURL;
  URL.createObjectURL = () => `blob:test-${++exportedUrl}`;
  try {
    const h = makeHarness({
      'GET /api/sessions/ses_m/memory': async () => Response.json({ memories }),
      'POST /api/sessions/ses_m/memory': async (body) => {
        if (body.action === 'remember') memories.push({ key: body.key, value: body.value });
        if (body.action === 'forget') {
          const idx = memories.findIndex(item => item.key === body.key);
          if (idx >= 0) memories.splice(idx, 1);
        }
        return Response.json({ ok: true });
      },
      'GET /api/sessions/ses_m/extensions': async () => Response.json({
        skills: ['review.md'], plugins: [{ name: 'demo', description: '示例插件' }],
        mcp_servers: [{ name: 'fs', transport: 'stdio', connected: true, tool_count: 5, enabled: true }],
      }),
      'GET /api/sessions/ses_m/git/status': async () => Response.json({ branch: 'main', added: 10, removed: 3, ahead: 1, behind: 0, stashes: 0, clean: false }),
      'GET /api/sessions/ses_m/git/diff': async () => Response.json({ diff: 'diff --git a/a b/a\n+hello' }),
      'GET /api/sessions/ses_m/git/log': async () => Response.json({ log: 'abc123 commit message' }),
      'GET /api/sessions/ses_m/git/files': async () => Response.json({ files: [{ path: 'src/a.rs', status: 'M' }] }),
      'GET /api/sessions/ses_m/export': async () => Response.json({ events: [{ type: 'session.created' }] }),
      'GET /api/approvals': async () => Response.json([{ id: 'ap1', summary: '运行 shell 命令', status: 'pending' }]),
      'GET /api/tasks': async () => Response.json([{ id: 't1', title: '夜间构建', status: 'scheduled', cron: '0 0 * * *' }]),
    });
    h.page.localThreadId = 'ses_m';
    h.page.localSession = { daemonSessionId: 'ses_m', workspace: '/ws' };

    await h.page.runLocalCommand('/remember owner=Detrital');
    assert.ok(h.page.messages.at(-1).content.includes('已记住'));
    await h.page.runLocalCommand('/recall Det');
    assert.ok(h.page.messages.at(-1).content.includes('Detrital'));
    await h.page.runLocalCommand('/memory');
    assert.ok(h.page.messages.at(-1).content.includes('lang'));
    await h.page.runLocalCommand('/forget owner');
    assert.equal(memories.length, 1);

    await h.page.runLocalCommand('/skills');
    assert.ok(h.page.messages.at(-1).content.includes('review.md'));
    await h.page.runLocalCommand('/mcp');
    assert.ok(h.page.messages.at(-1).content.includes('已连接'));

    await h.page.runLocalCommand('/git');
    assert.ok(h.page.messages.at(-1).content.includes('main') && h.page.messages.at(-1).content.includes('+10'));
    await h.page.runLocalCommand('/diff');
    assert.ok(h.page.messages.at(-1).content.includes('```diff') && h.page.messages.at(-1).content.includes('+hello'));
    await h.page.runLocalCommand('/log');
    assert.ok(h.page.messages.at(-1).content.includes('abc123'));
    await h.page.runLocalCommand('/ls');
    assert.ok(h.page.messages.at(-1).content.includes('src/a.rs'));

    await h.page.runLocalCommand('/tasks');
    assert.ok(h.page.messages.at(-1).content.includes('夜间构建'));
    await h.page.runLocalCommand('/approvals');
    assert.ok(h.page.messages.at(-1).content.includes('运行 shell 命令'));

    await h.page.runLocalCommand('/pwd');
    assert.ok(h.page.messages.at(-1).content.includes('/ws'));

    h.page.messages.push({ role: 'assistant', content: '回复内容 ABC' });
    await h.page.runLocalCommand('/copy');
    assert.deepEqual(h.clipboardWrites.at(-1), '回复内容 ABC');

    await h.page.runLocalCommand('/export');
    assert.equal(exportedUrl, 1, '/export builds a downloadable JSON blob');

    // plain-text daemon errors surface cleanly without uncaught rejection
    const failHarness = makeHarness({
      'GET /api/sessions/ses_m/git/status': async () => new Response('not a git repository', { status: 400 }),
    });
    failHarness.page.localThreadId = 'ses_m';
    failHarness.page.localSession = { daemonSessionId: 'ses_m' };
    await failHarness.page.runLocalCommand('/git');
    assert.ok(failHarness.page.messages.at(-1).content.includes('not a git repository'));
  } finally {
    URL.createObjectURL = origCreate;
  }
}

function keyEvent(key, extra = {}) {
  return { key, shiftKey: false, isComposing: false, preventDefault() {}, stopImmediatePropagation() {}, ...extra };
}

async function testSlashAutocomplete() {
  const h = makeHarness();
  h.page.localThreadId = 'ses_auto';
  h.page.localSession = { daemonSessionId: 'ses_auto' };
  const input = new FakeElement('textarea', h.document);
  input.value = '';
  input.style.height = '';
  input.getBoundingClientRect = () => ({ left: 24, top: 700, width: 520 });
  h.byId.set('baInput', input);

  input.value = '/';
  h.page.syncSlashMenu();
  const menu = h.page._slashMenuEl;
  assert.ok(menu && menu.hidden === false, 'typing / opens slash menu');
  assert.ok(h.page._slashMatches.length >= 10, 'bare / lists common commands');

  input.value = '/chec';
  h.page.syncSlashMenu();
  assert.equal(h.page._slashMatches.length, 1);
  assert.equal(h.page._slashMatches[0].name, 'checkpoint');
  const handledEnter = h.page.handleSlashMenuKey(keyEvent('Enter'));
  assert.equal(handledEnter, true);
  assert.equal(input.value, '', 'Enter on an executable command clears input and runs it');
  assert.equal(menu.hidden, true, 'menu closes after execution');
  await h.clock.settle();
  assert.ok(h.requests.some(r => r.path === '/api/sessions/ses_auto/checkpoint' && r.method === 'POST'));

  // needsArg command completes into input on Enter instead of running
  input.value = '/rem';
  input.value = '/remember';
  h.page._slashDismissedFor = '';
  h.page.syncSlashMenu();
  assert.ok(h.page.handleSlashMenuKey(keyEvent('Tab')));
  assert.equal(input.value, '/remember ');
  input.value = '/forget';
  h.page.syncSlashMenu();
  h.page.handleSlashMenuKey(keyEvent('Enter'));
  assert.equal(input.value, '/forget ');

  // Escape dismisses for the current token
  input.value = '/git';
  h.page._slashDismissedFor = '';
  h.page.syncSlashMenu();
  assert.equal(menu.hidden, false);
  assert.equal(h.page.handleSlashMenuKey(keyEvent('Escape')), true);
  assert.equal(menu.hidden, true);
  h.page.handleSlashMenuKey(keyEvent('ArrowDown'));
  assert.equal(menu.hidden, true, 'dismissed token does not reopen on arrows');

  // plain message text never opens slash menu
  input.value = '普通消息';
  h.page._slashDismissedFor = '';
  h.page.syncSlashMenu();
  assert.equal(menu.hidden, true);

  // ArrowDown selection + Enter executes highlighted command (/status)
  h.page.messages = [];
  input.value = '/sta';
  h.page.syncSlashMenu();
  assert.equal(h.page._slashMatches[0].name, 'status');
  assert.equal(h.page.handleSlashMenuKey(keyEvent('Enter')), true);
  assert.equal(input.value, '');
  assert.ok(h.page.messages.at(-1).content.includes('当前状态'));
}

(async () => {
  assert.ok(indexHtml.includes('data-open-connect'), 'composer tools popover offers the connect entry');
  assert.ok(agentCss.includes('.ba-connect-center'), 'connect center styles are embedded in blora-agent.css');
  assert.ok(!agentSource.slice(agentSource.indexOf('async openConnectCenter('), agentSource.indexOf('async loadHistory()')).includes('⠋'),
    'loaders must use bloraStar spinner, not braille spinners');
  await testConnectSlashAndHelp();
  await testOAuthLoginFlow();
  await testApiKeyPlainTextErrorAndSave();
  await testRemotePairReconnectUnpair();
  await testSlashHelpAliasesAndPermissions();
  await testSessionLifecycleCommands();
  await testMemoryGitExtensionsAndExport();
  await testSlashAutocomplete();
  console.log('PASS: Web /connect command, common slash commands (/help fork archive compact memory git etc.) and autocomplete');
})().catch(error => { console.error(error); process.exitCode = 1; });
