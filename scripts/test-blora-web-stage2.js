'use strict';

// Regression checks for the desktop Web UI stage-two features:
// - local adapter tracks side sessions per parent and filters them from history
// - right panel mounts the interactive terminal through the daemon PTY API
// - side chat runs in its own session without touching the main transcript
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

function adapterContext(nativeFetch, storage) {
  const window = {
    location: { origin: 'http://127.0.0.1:18571' },
    fetch: nativeFetch,
    addEventListener() {},
  };
  const context = vm.createContext({
    window,
    document: { getElementById() { return null; }, addEventListener() {} },
    localStorage: {
      getItem: key => storage.get(key) ?? null,
      setItem: (key, value) => storage.set(key, String(value)),
    },
    Response,
    URL,
    TextEncoder,
    TextDecoder,
    crypto: require('node:crypto'),
    setTimeout: () => 1,
    clearTimeout() {},
    console,
  });
  vm.runInContext(read('web/blora-local-adapter.js'), context, { filename: 'blora-local-adapter.js' });
  return window;
}

async function testLocalAdapterSideSessions() {
  const storage = new Map();
  const requests = [];
  const sessions = [
    { id: 'ses_main', workspace_path: '/tmp/ws', title: '主会话', mode: 'code', updated_at: '2026-01-01T00:00:00Z', last_sequence: 4 },
    { id: 'ses_fork', parent_session_id: 'ses_main', workspace_path: '/tmp/ws', title: '主会话 (fork)', mode: 'code', updated_at: '2026-01-01T00:02:00Z', last_sequence: 2 },
    { id: 'ses_recap', parent_session_id: 'ses_main', workspace_path: '/tmp/ws', title: '[recap] 自动回顾', mode: 'code', updated_at: '2026-01-01T00:03:00Z', last_sequence: 2 },
    { id: 'ses_subagent', parent_session_id: 'ses_main', workspace_path: '/tmp/ws', title: 'subagent: worker', mode: 'code', updated_at: '2026-01-01T00:04:00Z', last_sequence: 2 },
    { id: 'ses_child_untitled', parent_session_id: 'ses_main', workspace_path: '/tmp/ws', title: null, mode: 'code', updated_at: '2026-01-01T00:05:00Z', last_sequence: 2 },
  ];
  const nativeFetch = async (url, init = {}) => {
    const parsed = new URL(String(url), 'http://127.0.0.1:18571');
    requests.push({ url: parsed.pathname + parsed.search, method: init.method || 'GET', body: init.body });
    if (parsed.pathname === '/api/sessions' && (init.method || 'GET') === 'GET') {
      return Response.json(sessions);
    }
    if (parsed.pathname === '/api/sessions' && init.method === 'POST') {
      const created = { id: 'ses_side', workspace_path: '/tmp/ws', title: '侧边对话', mode: 'code', last_sequence: 0 };
      sessions.push(created);
      return Response.json(created, { status: 201 });
    }
    return Response.json({}, { status: 404 });
  };
  const window = adapterContext(nativeFetch, storage);

  const connectors = await (await window.fetch('/api/connectors')).json();
  assert.ok(connectors[0].capabilities.includes('terminal.pty'));

  const created = await window.fetch('/api/connectors/local/sessions', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ kind: 'side', parentThreadId: 'ses_main', workspaceId: 'ws_x', mode: 'code', title: '侧边对话' }),
  });
  assert.equal(created.status, 201);
  const side = await created.json();
  assert.equal(side.id, 'ses_side');
  assert.equal(side.parentThreadId, 'ses_main');
  assert.match(requests.at(-1).body, /"title":"侧边对话"/);
  assert.match(requests.at(-1).body, /"kind":"side"/);

  const mainThreads = await (await window.fetch('/api/connectors/threads')).json();
  assert.deepEqual(mainThreads.map(item => item.id).sort(), ['ses_fork', 'ses_main']);

  const sideThreads = await (await window.fetch('/api/connectors/threads?kind=side&parentThreadId=ses_main')).json();
  assert.deepEqual(sideThreads.map(item => item.id), ['ses_side']);
  const otherSide = await (await window.fetch('/api/connectors/threads?kind=side&parentThreadId=ses_other')).json();
  assert.deepEqual(otherSide, []);

  const stored = JSON.parse(storage.get('blora-local-side-sessions'));
  assert.equal(stored[0].id, 'ses_side');
  assert.equal(stored[0].parentThreadId, 'ses_main');
}

class FakeElement {
  constructor(tag, id = '') {
    this.tagName = String(tag).toUpperCase();
    this.id = id;
    this.children = [];
    this.dataset = {};
    this.style = { setProperty() {} };
    this.attributes = {};
    this.hidden = false;
    this.disabled = false;
    this.value = '';
    this.title = '';
    this.className = '';
    this._text = '';
    this._html = '';
    this.parentElement = null;
    this.scrollTop = 0;
    this.scrollHeight = 0;
    this.onclick = null;
    this.onsubmit = null;
    this.onkeydown = null;
    this.selectionStart = 0;
    this.selectionEnd = 0;
    const classes = new Set();
    this.classList = {
      contains: name => classes.has(name) || this.className.split(/\s+/).includes(name),
      add: (...names) => names.forEach(name => classes.add(name)),
      remove: (...names) => names.forEach(name => classes.delete(name)),
      toggle: (name, force) => {
        const next = force === undefined ? !this.classList.contains(name) : !!force;
        if (next) classes.add(name); else classes.delete(name);
        return next;
      },
    };
  }
  set textContent(value) { this._text = String(value ?? ''); this.children = []; }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  set innerHTML(value) { this._html = String(value ?? ''); this._text = this._html.replace(/<[^>]*>/g, ''); this.children = []; }
  get innerHTML() { return this._html; }
  get lastElementChild() { return this.children.at(-1) || null; }
  append(...nodes) {
    for (const node of nodes) {
      const child = typeof node === 'string' ? Object.assign(new FakeElement('span'), { textContent: node }) : node;
      child.parentElement = this;
      this.children.push(child);
    }
  }
  appendChild(node) { this.append(node); return node; }
  replaceChildren(...nodes) { this.children = []; this._text = ''; this._html = ''; this.append(...nodes); }
  remove() {
    if (!this.parentElement) return;
    this.parentElement.children = this.parentElement.children.filter(child => child !== this);
    this.parentElement = null;
  }
  querySelector(selector) {
    const match = node => {
      if (selector.startsWith('.')) return node.classList.contains(selector.slice(1));
      if (selector.startsWith('#')) return node.id === selector.slice(1);
      const attr = selector.match(/^\[([^=\]]+)="([^"]*)"\]$/);
      if (attr) return node.attributes[attr[1]] === attr[2] || node.dataset[attr[1].replace(/^data-/, '').replace(/-([a-z])/g, (_, c) => c.toUpperCase())] === attr[2];
      return node.tagName.toLowerCase() === selector.toLowerCase();
    };
    for (const child of this.children) {
      if (match(child)) return child;
      const found = child.querySelector(selector);
      if (found) return found;
    }
    return null;
  }
  querySelectorAll() { return []; }
  contains(node) {
    if (node === this) return true;
    return this.children.some(child => child.contains?.(node));
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  focus() {}
  getBoundingClientRect() { return { left: 0, right: 0, top: 0, bottom: 0, width: 0, height: 0 }; }
}

async function flush() {
  for (let i = 0; i < 6; i += 1) await new Promise(resolve => setImmediate(resolve));
}

async function testRightPanelTerminalAndSideChat() {
  const storage = new Map([
    ['blora-rp-open', '1'],
    ['blora-rp-width', '420'],
    ['blora-rp-tab', 'chat'],
  ]);
  const nodes = new Map();
  const get = id => {
    if (!nodes.has(id)) nodes.set(id, new FakeElement('div', id));
    return nodes.get(id);
  };
  const rootNode = get('bloraAgentPage');
  rootNode.classList.add('active');
  const panel = get('baRightPanel');
  panel.hidden = true;
  panel.parentElement = { clientWidth: 1500, classList: new FakeElement('body').classList, style: { setProperty() {} } };
  const document = {
    hidden: false,
    getElementById: get,
    createElement: tag => new FakeElement(tag),
    querySelectorAll() { return []; },
    querySelector() { return null; },
    addEventListener() {},
  };
  let sseController;
  const requests = [];
  const window = {
    innerWidth: 1600,
    addEventListener() {},
    ResizeObserver: undefined,
    getSelection: () => ({ toString: () => '' }),
  };
  const mounted = [];
  window.BaPty = { mount: options => { mounted.push(options); } };
  const context = vm.createContext({
    window,
    document,
    MutationObserver: class { observe() {} },
    ResizeObserver: class { observe() {} disconnect() {} },
    localStorage: { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, String(value)) },
    setInterval: () => 1,
    clearInterval() {},
    setTimeout: () => 1,
    clearTimeout() {},
    console,
    t: text => text,
    confirm: () => true,
    encodeURIComponent,
    AbortController,
  });
  window.document = document;
  window.localStorage = context.localStorage;
  let pendingApprovals = [];
  let pendingInputs = [];
  const fetchMock = async (url, init = {}) => {
    const parsed = new URL(String(url), 'http://127.0.0.1:18571');
    const method = (init.method || 'GET').toUpperCase();
    requests.push({ url: parsed.pathname + parsed.search, method, body: init.body });
    if (parsed.pathname === '/api/connectors/threads' && parsed.searchParams.get('kind') === 'side') {
      return Response.json([]);
    }
    if (parsed.pathname === '/api/connectors/local/sessions' && method === 'POST') {
      return Response.json({ id: 'ses_side', daemonSessionId: 'ses_side', parentThreadId: 'ses_main' }, { status: 201 });
    }
    if (parsed.pathname === '/api/connectors/threads/ses_side/runs' && method === 'POST') {
      return Response.json({ requestId: JSON.parse(init.body).requestId, status: 'running' }, { status: 202 });
    }
    if (parsed.pathname === '/api/connectors/threads/ses_side/pending') {
      return Response.json({ approvals: pendingApprovals, inputs: pendingInputs, recap: null });
    }
    if (parsed.pathname === '/api/connectors/threads/ses_side/pending/inp_1/input' && method === 'POST') {
      pendingInputs = [];
      return Response.json({ ok: true });
    }
    if (parsed.pathname === '/api/connectors/threads/ses_side/pending/apr_1/approval' && method === 'POST') {
      pendingApprovals = [];
      return Response.json({ ok: true });
    }
    if (parsed.pathname === '/api/connectors/threads/ses_side/events') {
      const stream = new ReadableStream({ start(controller) { sseController = controller; } });
      return new Response(stream, { status: 200, headers: { 'Content-Type': 'text/event-stream' } });
    }
    if (parsed.pathname === '/api/connectors/threads/t1/processes') {
      return Response.json({ processes: [] });
    }
    return Response.json({ error: 'not found' }, { status: 404 });
  };
  window.fetch = fetchMock;
  context.fetch = (...args) => window.fetch(...args);
  vm.runInContext(read('web/ba-right-panel.js'), context, { filename: 'ba-right-panel.js' });
  const panelApi = window.BaRightPanel;
  const owner = {
    csrfHeaders: async headers => headers,
    loadConnectors: async () => true,
    mountBloraLoader() {},
    renderRich: text => `<p>${String(text || '').replace(/</g, '&lt;')}</p>`,
    async readLocalEvents(response, signal, onEvent) {
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      while (true) {
        const chunk = await reader.read();
        if (chunk.done) break;
        buffer += decoder.decode(chunk.value, { stream: true });
        const parts = buffer.split(/\r?\n\r?\n/);
        buffer = parts.pop() || '';
        for (const part of parts) {
          const line = part.split('\n').find(item => item.startsWith('data:'));
          if (!line) continue;
          const text = line.slice(line.startsWith('data: ') ? 6 : 5);
          let event;
          try { event = JSON.parse(text); } catch (_) { continue; }
          if (!signal.aborted) onEvent(event);
        }
      }
    },
  };
  const connector = {
    id: 'local',
    name: '本机电脑',
    online: true,
    capabilities: ['files.read', 'files.write', 'processes.read', 'processes.kill', 'terminal.pty', 'sessions.read'],
  };
  const session = { threadId: 't1', daemonSessionId: 'ses_main', workspaceId: 'ws_1' };
  panelApi.sync(owner, connector, session, true);
  await flush();
  assert.equal(get('baRpChat').hidden, false);
  assert.equal(get('baRpSend').disabled, false);

  get('baRpPrompt').value = '看看这个文件';
  get('baRpForm').onsubmit({ preventDefault() {} });
  await flush();
  const sessionCreate = requests.find(item => item.url === '/api/connectors/local/sessions' && item.method === 'POST');
  assert.ok(sessionCreate);
  assert.equal(JSON.parse(sessionCreate.body).kind, 'side');
  assert.equal(JSON.parse(sessionCreate.body).parentThreadId, 't1');
  const runPost = requests.find(item => item.url === '/api/connectors/threads/ses_side/runs');
  assert.ok(runPost);
  const runBody = JSON.parse(runPost.body);
  assert.equal(runBody.prompt, '看看这个文件');
  assert.match(runBody.requestId, /^req_/);
  assert.ok(sseController);
  assert.equal(get('baRpMessages').children[0].dataset.role, 'user');

  const send = text => sseController.enqueue(new TextEncoder().encode(`data:${JSON.stringify(text)}\n\n`));
  send({ kind: 'run.event', sequence: 1, requestId: runBody.requestId, event: { type: 'assistant.delta', payload: { text: '好的' }, sequence: 1 } });
  await flush();
  // Streaming deltas stay as plain text in the bubble; Markdown is parsed once on completion.
  const streamingBubble = get('baRpMessages').children[1].querySelector('.ba-markdown');
  assert.match(streamingBubble.textContent, /好的/);
  assert.ok(streamingBubble.classList.contains('ba-markdown--streaming'));
  send({ kind: 'run.event', sequence: 2, requestId: runBody.requestId, event: { type: 'assistant.message.completed', payload: { text: '好的，已完成' }, sequence: 2 } });
  send({ kind: 'run.status', status: 'succeeded', requestId: runBody.requestId });
  await flush();
  assert.match(get('baRpMessages').children[1].querySelector('.ba-markdown').innerHTML, /已完成/);
  assert.equal(get('baRpStop').hidden, true);

  // Pending approvals in the side session are rendered in the panel and resolved
  // through the side session only.
  pendingApprovals = [{
    approvalId: 'apr_1', sessionId: 'ses_side', runId: 'run_1', capability: 'shell', summary: 'rm -rf tmp',
  }];
  send({ kind: 'approval.requested', approvalId: 'apr_1', sessionId: 'ses_side', runId: 'run_1' });
  await flush();
  assert.equal(get('baRpPending').children.length, 1);
  const allowButton = get('baRpPending').querySelector('.ba-rp-card__actions').children[0];
  allowButton.onclick();
  await flush();
  const resolved = requests.find(item => item.url === '/api/connectors/threads/ses_side/pending/apr_1/approval');
  assert.ok(resolved);
  assert.equal(JSON.parse(resolved.body).allow, true);
  assert.equal(get('baRpPending').children.length, 0);

  pendingInputs = [{
    inputRequestId: 'inp_1', sessionId: 'ses_side', runId: 'run_1', question: '名字？',
    questions: [{ id: 'q1', kind: 'text', question: '名字？' }], options: [],
  }];
  send({ kind: 'input.requested', inputRequestId: 'inp_1', sessionId: 'ses_side', runId: 'run_1' });
  await flush();
  assert.equal(get('baRpPending').children.length, 1);
  const inputCard = get('baRpPending').children[0];
  inputCard.querySelector('.ba-rp-input').value = 'Alice';
  inputCard.querySelector('.ba-rp-card__actions').children[0].onclick();
  await flush();
  const answered = requests.find(item => item.url === '/api/connectors/threads/ses_side/pending/inp_1/input');
  assert.ok(answered);
  assert.equal(JSON.parse(answered.body).answer, '1. 名字？：Alice');
  assert.equal(get('baRpPending').children.length, 0);

  // Switching the main session resets the side pane without reusing the old side.
  panelApi.sync(owner, connector, { threadId: 't2', daemonSessionId: 'ses_main_2', workspaceId: 'ws_1' }, true);
  await flush();
  assert.equal(get('baRpMessages').children.length, 1);
  assert.match(get('baRpMessages').children[0].textContent, /发送消息开始侧聊/);

  // Terminal tab mounts xterm against the daemon PTY API, not the connector API.
  storage.set('blora-rp-tab', 'terminal');
  panelApi.open('terminal');
  await flush();
  assert.equal(mounted.length, 1);
  assert.equal(mounted[0].base, '/api/sessions/ses_main_2/terminal');
  assert.equal(get('baRpShellBar').hidden, false);
}

function testStageTwoStatic() {
  const html = read('web/index.html');
  assert.match(html, /href="\/vendor\/xterm\/xterm\.css"/);
  assert.match(html, /src="\/ba-pty\.js"/);
  assert.ok(html.indexOf('/ba-pty.js') < html.indexOf('/ba-right-panel.js'));
  assert.match(html, /id="baRpShellBar"/);
  assert.match(html, /id="baRpPending"/);
  assert.match(html, /id="baRpChat"/);
  const panel = read('web/ba-right-panel.js');
  assert.match(panel, /window\.BaPty\.mount/);
  assert.match(panel, /\/api\/sessions\/\$\{enc\(session\.daemonSessionId\)\}\/terminal/);
  assert.match(panel, /kind=side&parentThreadId/);
  assert.match(panel, /pending\/\$\{enc\(item\.approvalId\)\}\/approval/);
  assert.match(panel, /pending\/\$\{enc\(item\.inputRequestId\)\}\/input/);
  assert.match(panel, /\$\('ShellBar'\)\.hidden = !pty/);
  const agent = read('web/blora-agent.js');
  assert.match(agent, /dataLine\.startsWith\('data: '\) \? 6 : 5/);
  const pty = read('web/ba-pty.js');
  assert.match(pty, /\/events/);
  assert.match(pty, /\/input/);
  assert.match(pty, /\/resize/);
  assert.match(pty, /\/close/);
  const routes = read('crates/blora-server/src/app_routes.rs');
  assert.match(routes, /\/ba-pty\.js/);
  assert.match(routes, /\/vendor\/xterm\/xterm\.js/);
  assert.match(routes, /merge\(terminal_routes\(\)\)/);
  const api = read('crates/blora-server/src/terminal_api.rs');
  assert.match(api, /\/api\/sessions\/\{id\}\/terminal\/open/);
  assert.match(api, /\/api\/sessions\/\{id\}\/terminal\/\{terminal_id\}\/events/);
  const core = read('crates/blora-server/src/terminal_core.rs');
  assert.match(core, /IDLE/);
  assert.match(core, /MAX_PENDING/);
}

(async () => {
  await testLocalAdapterSideSessions();
  await testRightPanelTerminalAndSideChat();
  testStageTwoStatic();
  console.log('PASS: stage-two web fixes (terminal PTY mount, side chat session isolation, pending cards)');
})().catch(error => { console.error(error); process.exitCode = 1; });
