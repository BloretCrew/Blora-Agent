'use strict';

// Regression checks for applying 「开启新对话时」 defaults on the Web page:
// - the local adapter model list includes CrewRouter models
// - opening the page / starting a new conversation selects the configured default model
// - submitting a message uses the configured default even before the picker updates

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

function adapterContext(nativeFetch) {
  const storage = new Map();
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
    setTimeout,
    clearTimeout,
    console,
  });
  vm.runInContext(read('web/blora-local-adapter.js'), context, { filename: 'blora-local-adapter.js' });
  return window;
}

async function testLocalAdapterModelsIncludeCrewRouter() {
  const requested = [];
  const nativeFetch = async (url) => {
    const parsed = new URL(String(url), 'http://127.0.0.1:18571');
    requested.push(parsed.pathname + parsed.search);
    if (parsed.pathname === '/api/providers') {
      return Response.json({
        providers: [
          { id: 'openai', name: 'OpenAI', has_api_key: true, models: [{ id: 'gpt-4o', name: 'GPT-4o' }] },
        ],
      });
    }
    if (parsed.pathname === '/api/crewrouter/connection') {
      return Response.json({ connected: true, base_url: 'https://crewrouter.com', has_api_key: true });
    }
    if (parsed.pathname === '/api/crewrouter/models') {
      const page = Number(parsed.searchParams.get('page') || '1');
      if (page === 1) {
        return Response.json({
          models: [
            { model_id: 'gpt-5', name: 'GPT-5', provider_name: 'OpenAI', team_name: 'team' },
            { model_id: 'anthropic/claude-sonnet-4', name: 'Claude Sonnet 4', provider_name: 'Anthropic' },
          ],
          page: 1,
          has_more: false,
        });
      }
      return Response.json({ models: [], page, has_more: false });
    }
    return Response.json({}, { status: 404 });
  };
  const window = adapterContext(nativeFetch);
  const models = await (await window.fetch('/api/user/models')).json();
  const ids = models.map(item => item.id);
  assert.ok(ids.includes('openai::gpt-4o'), `saved provider model missing: ${ids}`);
  assert.ok(ids.includes('crewrouter::gpt-5'), `crewrouter model missing: ${ids}`);
  assert.ok(ids.includes('crewrouter::anthropic/claude-sonnet-4'), `slashed crewrouter model missing: ${ids}`);
  const crew = models.find(item => item.id === 'crewrouter::anthropic/claude-sonnet-4');
  assert.equal(crew.provider_id, 'crewrouter');
  assert.equal(crew.model_id, 'anthropic/claude-sonnet-4');
  assert.equal(crew.name, 'Claude Sonnet 4');
  assert.ok(requested.some(item => item.startsWith('/api/crewrouter/models?page=1')));
}

function fakeElement(id) {
  const classes = new Set();
  return {
    id,
    value: '',
    hidden: false,
    disabled: false,
    textContent: '',
    title: '',
    dataset: {},
    style: { setProperty() {} },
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
    querySelector() { return null; },
    querySelectorAll() { return []; },
    appendChild() {},
    insertBefore() {},
    addEventListener() {},
    removeAttribute() {},
    setAttribute() {},
    replaceChildren() {},
  };
}

function agentHarness(initialStorage = {}) {
  const elements = new Map();
  const store = new Map(Object.entries(initialStorage));
  for (const id of ['baModel', 'baModelPicker', 'baPermission', 'baAgentMode', 'baContextSummary', 'baContextBtn', 'baInput', 'baComposer']) {
    elements.set(id, fakeElement(id));
  }
  const window = {
    addEventListener() {},
    removeEventListener() {},
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    customElements: { whenDefined: async () => {} },
    innerHeight: 900,
    innerWidth: 1280,
    app: { showToast() {} },
    location: { origin: 'http://127.0.0.1:8787' },
  };
  const document = {
    hidden: false,
    getElementById: id => elements.get(id) || null,
    querySelector: () => null,
    querySelectorAll: () => [],
    addEventListener() {},
    createElement: tag => fakeElement(tag),
  };
  const sandbox = {
    window,
    document,
    Dom: { escapeHtml: value => String(value ?? '') },
    t: value => value,
    localStorage: {
      getItem: key => (store.has(key) ? store.get(key) : null),
      setItem: (key, value) => store.set(key, String(value)),
      removeItem: key => store.delete(key),
    },
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    Response,
    URL,
    console,
    location: window.location,
  };
  sandbox.globalThis = sandbox;
  vm.runInContext(read('web/blora-agent.js'), vm.createContext(sandbox), { filename: 'blora-agent.js' });
  const page = window.BloraAgentPage;
  assert.ok(page, 'blora-agent.js must register window.BloraAgentPage');
  page.mode = 'chat';
  page.bound = true;
  page.connectors = [{ id: 'local', name: '本机电脑', status: 'active', online: true }];
  page.connectorId = 'local';
  page.workspaces = [];
  page.renderSidebar = () => {};
  page.applyThinkingControls = () => {};
  return { page, elements };
}

async function testComposerAppliesNewSessionDefaults() {
  const { page, elements } = agentHarness();
  page.models = [
    { id: 'openai::gpt-4o', provider_id: 'openai', model_id: 'gpt-4o', provider: 'OpenAI', name: 'GPT-4o' },
    { id: 'crewrouter::anthropic/claude-sonnet-4', provider_id: 'crewrouter', model_id: 'anthropic/claude-sonnet-4', provider: 'CrewRouter', name: 'Claude Sonnet 4' },
  ];
  // Opening a fresh page: the picker initially shows the first model.
  page.setModel(page.models[0].id);
  page._newSessionDefaults = {
    new_session_mode: 'work',
    new_session_permission_mode: 'acceptEdits',
    new_session_provider: 'crewrouter',
    new_session_model: 'anthropic/claude-sonnet-4',
  };
  page.applyNewSessionDefaultsToComposer();
  assert.equal(page.agentMode, 'work');
  assert.equal(page.localPermission, 'acceptEdits');
  assert.equal(page.selectedModel(), 'crewrouter::anthropic/claude-sonnet-4');
  assert.equal(page._resolveSessionModelId(), 'crewrouter::anthropic/claude-sonnet-4');

  // The saved user mode is authoritative: a default mode must not replace it.
  const { page: savedModePage } = agentHarness({ baAgentMode: 'agent' });
  savedModePage.agentMode = 'agent';
  savedModePage._newSessionDefaults = {
    new_session_mode: 'work',
    new_session_permission_mode: 'acceptEdits',
    new_session_provider: 'crewrouter',
    new_session_model: 'anthropic/claude-sonnet-4',
  };
  savedModePage.applyNewSessionDefaultsToComposer();
  assert.equal(savedModePage.agentMode, 'agent');
  assert.equal(savedModePage.localPermission, 'acceptEdits');

  // A default that is missing from the fetched list is still kept so the first
  // run uses the configured model.
  page.models = [];
  page.setModel('');
  page._newSessionDefaults = {
    new_session_provider: 'crewrouter',
    new_session_model: 'gpt-5',
  };
  page.applyNewSessionDefaultsToComposer();
  assert.equal(page.selectedModel(), 'crewrouter::gpt-5');
  assert.equal(page._resolveSessionModelId(), 'crewrouter::gpt-5');

  // When a model list arrives later, the configured default wins over the first model.
  page._newSessionDefaults = {
    new_session_provider: 'openai',
    new_session_model: 'gpt-4o',
  };
  page.models = [
    { id: 'crewrouter::gpt-5', provider_id: 'crewrouter', model_id: 'gpt-5', provider: 'CrewRouter', name: 'GPT-5' },
    { id: 'openai::gpt-4o', provider_id: 'openai', model_id: 'gpt-4o', provider: 'OpenAI', name: 'GPT-4o' },
  ];
  page.setModel('');
  page.renderModelSelect();
  assert.equal(page.selectedModel(), 'openai::gpt-4o');

  // Without a configured default, the first model is still selected.
  page._newSessionDefaults = {};
  page.setModel('');
  page.renderModelSelect();
  assert.equal(page.selectedModel(), 'crewrouter::gpt-5');
  assert.equal(elements.get('baModel').value, 'crewrouter::gpt-5');

  // CrewRouter rows use human names, and unknown opaque ids stay short in labels.
  page.models = [
    {
      id: 'crewrouter::66e8df01-b487-4859-89cd-c4710e93cc02',
      provider_id: 'crewrouter',
      model_id: '66e8df01-b487-4859-89cd-c4710e93cc02',
      provider: 'CrewRouter',
      name: 'deepseek-v4.1-flash',
    },
  ];
  page.setModel('crewrouter::66e8df01-b487-4859-89cd-c4710e93cc02');
  assert.equal(
    elements.get('baModel').value,
    'crewrouter::66e8df01-b487-4859-89cd-c4710e93cc02'
  );
  assert.equal(page.modelDisplayName(page.selectedModel()), 'CrewRouter · deepseek-v4.1-flash');
  page.models = [];
  page.setModel('crewrouter::11111111-2222-3333-4444-555555555555');
  assert.equal(page.modelDisplayName(page.selectedModel()), 'crewrouter · 11111111…');
}


async function testStartNewKeepsCurrentMode() {
  // Mode inherited from an opened thread (not yet persisted to localStorage)
  // must survive clicking "新对话" even when the configured default is code.
  const { page } = agentHarness();
  page.agentMode = 'agent';
  page.loadNewSessionDefaults = async () => ({
    new_session_mode: 'code',
    new_session_permission_mode: 'auto',
  });
  page.loadHistory = async () => {};
  page.fadeThreadOut = async () => {};
  await page.startNew();
  assert.equal(page.agentMode, 'agent');

  const { page: workPage } = agentHarness({ baAgentMode: 'agent' });
  workPage.agentMode = 'work';
  workPage.loadNewSessionDefaults = async () => ({ new_session_mode: 'code' });
  workPage.loadHistory = async () => {};
  workPage.fadeThreadOut = async () => {};
  await workPage.startNew();
  assert.equal(workPage.agentMode, 'work');
}

(async () => {
  await testLocalAdapterModelsIncludeCrewRouter();
  await testStartNewKeepsCurrentMode();
  await testComposerAppliesNewSessionDefaults();
  console.log('web new-session defaults regression checks passed');
})().catch(error => {
  console.error(error);
  process.exit(1);
});
