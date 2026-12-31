'use strict';

// Regression checks for the desktop Web UI stage-one fixes:
// - workspace file reads use `editable=true` and preserve plain-text errors
// - switching sessions never flashes the right-panel offline banner
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

async function testLocalAdapterFiles() {
  const requested = [];
  const localStorage = new Map();
  let nextResponse = () => Response.json({ contents: 'hello', revision: 'r1' });
  const window = {
    location: { origin: 'http://127.0.0.1:18571' },
    fetch: async (url) => {
      requested.push(String(url));
      return nextResponse();
    },
    addEventListener() {},
  };
  const context = vm.createContext({
    window,
    document: { getElementById() { return null; }, addEventListener() {} },
    localStorage: {
      getItem: key => localStorage.get(key) ?? null,
      setItem: (key, value) => localStorage.set(key, value),
    },
    Response,
    URL,
    TextEncoder,
    TextDecoder,
    crypto: require('node:crypto'),
    setTimeout,
    clearTimeout,
    console,
  });
  vm.runInContext(read('web/blora-local-adapter.js'), context, { filename: 'blora-local-adapter.js' });

  const ok = await window.fetch('/api/connectors/threads/ses_1/files/content?path=a%2Eb');
  assert.equal(ok.status, 200);
  assert.deepEqual(await ok.json(), { contents: 'hello', revision: 'r1' });
  assert.match(requested.at(-1), /editable=true/);
  assert.doesNotMatch(requested.at(-1), /editable=1/);

  nextResponse = () => new Response('Failed to deserialize query string: editable', {
    status: 400,
    statusText: 'Bad Request',
    headers: { 'Content-Type': 'text/plain' },
  });
  const failed = await window.fetch('/api/connectors/threads/ses_1/files/content?path=a%2Eb');
  assert.equal(failed.status, 400);
  assert.match((await failed.json()).error, /Failed to deserialize query string/);
}

async function testRightPanelSwitchBanner() {
  const storage = new Map([['blora-rp-open', '0'], ['blora-rp-width', '360'], ['blora-rp-tab', 'files']]);
  const nodes = new Map();
  function element(id) {
    const classes = new Set();
    return {
      id, hidden: true, textContent: '', value: '', disabled: false,
      dataset: {}, style: { setProperty() {} },
      classList: {
        contains: name => classes.has(name),
        add: (...names) => names.forEach(name => classes.add(name)),
        remove: (...names) => names.forEach(name => classes.delete(name)),
        toggle(name, force) {
          const next = force === undefined ? !classes.has(name) : !!force;
          if (next) classes.add(name); else classes.delete(name);
          return next;
        },
      },
      replaceChildren() { this.children = []; },
      querySelectorAll() { return []; },
      querySelector() { return null; },
      append() {}, appendChild() {}, remove() {},
      setAttribute() {}, getAttribute() { return null; }, focus() {},
      getBoundingClientRect() { return { left: 0, right: 0, top: 0, bottom: 0, width: 0, height: 0 }; },
    };
  }
  const get = id => {
    if (!nodes.has(id)) nodes.set(id, element(id));
    return nodes.get(id);
  };
  const rootNode = get('bloraAgentPage');
  rootNode.classList.add('active');
  const panel = get('baRightPanel');
  panel.parentElement = { clientWidth: 1500, classList: element('body').classList, style: { setProperty() {} }, querySelectorAll() { return []; } };
  const window = {
    innerWidth: 1600,
    addEventListener() {},
    ResizeObserver: undefined,
  };
  const document = {
    hidden: false,
    getElementById: get,
    querySelectorAll() { return []; },
    querySelector() { return null; },
    addEventListener() {},
  };
  const context = vm.createContext({
    window,
    document,
    MutationObserver: class { observe() {} },
    ResizeObserver: class { observe() {} disconnect() {} },
    localStorage: { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value) },
    setInterval: () => 1,
    clearInterval() {},
    setTimeout,
    clearTimeout,
    console,
    t: text => text,
    confirm: () => true,
  });
  window.document = document;
  window.localStorage = context.localStorage;
  vm.runInContext(read('web/ba-right-panel.js'), context, { filename: 'ba-right-panel.js' });
  const panelApi = window.BaRightPanel;
  const owner = {
    csrfHeaders: async headers => headers,
    loadConnectors: async () => true,
    mountBloraLoader() {},
  };
  const connector = { id: 'local', name: '本机电脑', online: true, capabilities: ['files.read', 'files.write'] };
  const sessionA = { threadId: 't1', daemonSessionId: 'd1', workspaceId: 'w' };
  panelApi.sync(owner, connector, sessionA, true);
  const notice = get('baRpNotice');
  assert.equal(notice.hidden, true);

  // A session switch temporarily drops the session context; it must not show
  // the offline banner or wipe the panel during the switch.
  panelApi.sync(owner, connector, null, true, true);
  assert.equal(notice.hidden, true);
  panelApi.sync(owner, connector, { threadId: 't2', daemonSessionId: 'd2', workspaceId: 'w' }, true);
  assert.equal(notice.hidden, true);

  connector.online = false;
  panelApi.sync(owner, connector, { threadId: 't2', daemonSessionId: 'd2', workspaceId: 'w' }, true);
  assert.equal(notice.hidden, false);
  assert.match(notice.textContent, /离线/);

  connector.online = true;
  panelApi.sync(owner, connector, { threadId: 't2', daemonSessionId: 'd2', workspaceId: 'w' }, true);
  panelApi.sync(owner, connector, { threadId: 't2', daemonSessionId: 'd2', workspaceId: 'w' }, false);
  assert.equal(notice.hidden, false);
  assert.match(notice.textContent, /已离开本机模式/);
}

function testStageOneMarkup() {
  const html = read('web/index.html');
  assert.match(html, /id="baDetails"[^>]*popover/);
  assert.doesNotMatch(html, /id="baModeSwitch"/);
  assert.match(html, /popovertarget="baDetails"/);
  assert.match(html, /id="baContextBtn"/);
  assert.match(html, /aria-controls="baContextPanel"/);
  assert.match(html, /id="baModelPicker"/);
  const agent = read('web/blora-agent.js');
  assert.doesNotMatch(agent, /renderModeSwitch/);
  assert.match(agent, /data-provider-list/);
  assert.match(agent, /data-model-list/);
  assert.match(agent, /modelPickerLabel/);
  const css = read('web/blora-agent.css');
  assert.match(css, /#bloraAgentPage #baDetails:popover-open\s*\{/);
  assert.match(css, /\.ba-model-library-split\s*\{/);
  assert.match(css, /\.ba-model-provider-pane\s*\{/);
}

(async () => {
  await testLocalAdapterFiles();
  await testRightPanelSwitchBanner();
  testStageOneMarkup();
  console.log('PASS: stage-one web fixes (file reads, plain-text errors, session-switch banner, session bar and two-pane model library)');
})().catch(error => { console.error(error); process.exitCode = 1; });
