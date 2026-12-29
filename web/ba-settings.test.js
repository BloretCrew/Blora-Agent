// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const mod = require('./ba-settings.js');

const SAMPLE_ITEMS = [
  {
    config: {
      id: 'fs-1',
      platform: 'feishu',
      name: '工作飞书',
      enabled: true,
      workspace: '/tmp/ws',
      permissionMode: 'auto',
      dmPolicy: 'pairing',
      groupPolicy: 'mention',
      allowAllUsers: false,
      allowedUsers: [],
      groupAllowedIds: [],
      requireMention: true,
      appId: 'cli_123',
      appSecret: null,
      domain: 'feishu',
    },
    appSecretPreview: 'abcd…wxyz',
    state: 'online',
  },
  {
    config: {
      id: 'bb-1',
      platform: 'bluebubbles',
      name: '',
      enabled: false,
      permissionMode: 'default',
      dmPolicy: 'pairing',
      groupPolicy: 'disabled',
      allowAllUsers: false,
      allowedUsers: [],
      groupAllowedIds: [],
      requireMention: true,
      serverUrl: 'http://127.0.0.1:1234',
      password: null,
      mentionPatterns: [],
    },
    passwordPreview: 'pw12…7890',
    state: 'stopped',
  },
];

test('star spinner matches TUI sequence and ping-pong motion', () => {
  assert.deepEqual(mod.STAR_SEQUENCE, [
    '✦', '✧', '✩', '✪', '✫', '✬', '✭', '✮', '✯', '✰',
    '✴', '✵', '✶', '✷', '✸', '✹', '✺', '✻', '✼', '✽',
  ]);
  assert.equal(mod.starChar(0), '✦');
  assert.equal(mod.starChar(19), '✽');
  assert.equal(mod.starChar(20), '✼');
  assert.equal(mod.starChar(38), '✦');
  // No braille spinner symbols anywhere in module.
  const fs = require('node:fs');
  const src = fs.readFileSync(require('node:path').join(__dirname, 'ba-settings.js'), 'utf8');
  assert.doesNotMatch(src, /[⠋-⣿]/u);
});

test('formFromStatus never prefills masked secrets and buildChannelPayload sends null to preserve', () => {
  const form = mod.formFromStatus(SAMPLE_ITEMS[0]);
  assert.equal(form.appSecret, '');
  assert.equal(form.appId, 'cli_123');
  assert.equal(form.allowedUsersText, '');
  const payload = mod.buildChannelPayload(form);
  assert.equal(payload.appSecret, null);
  assert.equal(payload.id, 'fs-1');
  assert.equal(payload.platform, 'feishu');
  assert.equal(payload.groupPolicy, 'mention');
  assert.ok(!JSON.stringify(payload).includes('abcd'));

  // Changing password sets a non-empty new secret.
  form.appSecret = 'new-secret-value';
  assert.equal(mod.buildChannelPayload(form).appSecret, 'new-secret-value');
});

test('client validation enforces id charset and open requires allowAllUsers', () => {
  const f = mod.emptyForm('wecom', 'bad id!');
  assert.match(mod.validateFormClient(f), /渠道 ID/);
  f.id = 'wecom-main';
  f.dmPolicy = 'open';
  assert.match(mod.validateFormClient(f), /允许所有用户/);
  f.allowAllUsers = true;
  assert.equal(mod.validateFormClient(f), null);
});

test('cleanSvg strips xml prolog and rejects script injection', () => {
  const out = mod.cleanSvg('<?xml version="1.0"?><svg viewBox="0 0 10 10"><path d="M0 0"/></svg>');
  assert.ok(out.startsWith('<svg'));
  assert.equal(mod.cleanSvg('<svg><script>alert(1)</script></svg>'), '');
  assert.equal(mod.cleanSvg(''), '');
});

test('renderers escape user content and keep values out of markup', () => {
  const items = [{
    config: {
      ...SAMPLE_ITEMS[0].config,
      id: 'xss-1',
      name: '<img src=x onerror=alert(1)>',
    },
    state: 'error',
    lastError: '<script>steal()</script>',
  }];
  const html = mod.renderListHtml({ items, loading: false, notice: null, pairing: { pending: [], approved: [] } });
  assert.ok(!html.includes('<img src=x'));
  assert.ok(!html.includes('<script>steal'));
  assert.ok(html.includes('&lt;img'));
  assert.ok(html.includes('异常'));

  // QR view renders local SVG and does not leak qr_url into an attribute unescaped.
  const qrHtml = mod.renderQrHtml({
    qr: {
      kind: 'weixin',
      status: 'wait',
      qrSvg: '<?xml version="1.0"?><svg viewBox="0 0 4 4"><path d="M0 0h1v1H0z"/></svg>',
      qrUrl: 'https://liteapp.weixin.qq.com/q/abc?x="1"',
    },
  });
  assert.ok(qrHtml.includes('<svg viewBox="0 0 4 4">'));
  assert.ok(qrHtml.includes('&quot;1&quot;'));
});

test('pairing renderer lists pending and approved users with escaped ids', () => {
  const html = mod.renderPairingHtml({
    items: [{ config: { id: 'fs-1' } }],
    notice: null,
    pairing: {
      pending: [{ channelId: 'fs-1', platform: 'feishu', userId: 'ou_u1', expiresAtMs: 1700000000000 }],
      approved: [{ channelId: 'fs-1', platform: 'feishu', userId: 'ou_u2', approvedAtMs: 1700000000000 }],
    },
  });
  assert.ok(html.includes('ou_u1'));
  assert.ok(html.includes('ou_u2'));
  assert.ok(html.includes('data-action="pairing-approve"'));
  assert.ok(html.includes('data-action="pairing-revoke"'));
  assert.ok(html.includes('data-action="approve-by-code"'));
});

// ---------------------------------------------------------------------------
// Controller flow with a small fake blora-dialog root + mocked fetch
// ---------------------------------------------------------------------------

function makeFakeDialogEnv(routes) {
  const handlers = {};
  const fieldInputs = []; // test can populate fake [data-field] inputs before save
  const nsInputs = []; // fake [data-new-session-field] controls
  const bodyNode = { innerHTML: '' };
  const badgeNode = { textContent: '', hidden: true };

  function makeNode(tag) {
    const nodeHandlers = {};
    const node = {
      tagName: String(tag || '').toUpperCase(),
      id: '',
      className: '',
      hidden: false,
      innerHTML: '',
      textContent: '',
      dataset: {},
      style: {},
      parentNode: null,
      children: [],
      addEventListener(type, fn) { (nodeHandlers[type] = nodeHandlers[type] || []).push(fn); },
      removeEventListener(type, fn) {
        if (!nodeHandlers[type]) return;
        nodeHandlers[type] = nodeHandlers[type].filter(fn2 => fn2 !== fn);
      },
      dispatch(type, event) { (nodeHandlers[type] || []).forEach(fn => fn(event)); },
      setAttribute() {},
      getAttribute() { return null; },
      removeAttribute() {},
      appendChild(child) { child.parentNode = node; node.children.push(child); return child; },
      contains() { return true; },
      querySelector() { return null; },
      querySelectorAll() { return []; },
      closest() { return null; },
      hasAttribute() { return true; },
    };
    return node;
  }

  const mainHost = makeNode('main');
  const sidebarList = makeNode('div');
  sidebarList.id = 'baHistoryList';
  const pageNode = makeNode('section');
  pageNode.id = 'baSettingsPage';
  pageNode.querySelector = sel => {
    if (sel === '[data-settings-body]') return bodyNode;
    if (sel === '[data-nav-pairing-count]') return badgeNode;
    if (sel === '[data-field="allowAllUsers"]') {
      return { closest: () => ({ scrollIntoView() {} }) };
    }
    return null;
  };
  pageNode.querySelectorAll = sel => {
    if (sel === '[data-field]') return fieldInputs;
    if (sel === '[data-new-session-field]') return nsInputs;
    return [];
  };
  pageNode.close = () => pageNode.dispatch('blora-close', { target: pageNode });

  const doc = {
    body: mainHost,
    getElementById(id) {
      if (id === 'baSettingsPage') return pageNode.parentNode ? pageNode : null;
      if (id === 'baHistoryList') return sidebarList;
      if (id === 'bloraAgentPage') return mainHost;
      return null;
    },
    createElement(tag) {
      if (String(tag).toLowerCase() === 'section') return pageNode;
      return makeNode(tag);
    },
    querySelector(sel) {
      if (sel === '.ba-main') return mainHost;
      return null;
    },
    querySelectorAll(sel) {
      if (sel === '[data-nav-pairing-count]') return [badgeNode];
      return [];
    },
    addEventListener() {},
  };

  let sidebarState = null;
  let sidebarRendered = 0;
  const windowHandlers = {};
  const win = {
    innerWidth: 1200,
    app: { _csrfHeaders: (extra) => Promise.resolve(extra || {}) },
    addEventListener(type, fn) { (windowHandlers[type] = windowHandlers[type] || []).push(fn); },
    dispatchEvent(event) {
      (windowHandlers[event.type] || []).forEach(fn => fn(event));
      return true;
    },
  };
  win.BloraAgentPage = {
    renderSettingsSidebar(state) {
      sidebarState = state;
      const renderNav = win.BloraSettings && win.BloraSettings.renderNav;
      if (renderNav) sidebarList.innerHTML = renderNav(state);
    },
    renderSidebar() { sidebarRendered += 1; },
    toggleHistory() {},
  };
  global.window = win;
  global.document = doc;
  global.customElements = undefined;
  win.customElements = undefined;

  const calls = [];
  global.fetch = async (path, opts = {}) => {
    const method = opts.method || 'GET';
    const parsedBody = opts.body ? JSON.parse(opts.body) : null;
    calls.push({ path, method, body: parsedBody });
    for (const r of routes) {
      if (r.method === method && (r.match ? r.match(path) : path === r.path)) {
        const data = typeof r.reply === 'function' ? r.reply(parsedBody, path) : r.reply;
        const status = r.status || 200;
        return {
          ok: status >= 200 && status < 300,
          status,
          async text() { return JSON.stringify(data); },
        };
      }
    }
    return { ok: false, status: 404, async text() { return JSON.stringify({ error: 'not found: ' + path }); } };
  };

  return {
    root: pageNode,
    bodyNode,
    sidebarList,
    calls,
    fieldInputs,
    nsInputs,
    get sidebarState() { return sidebarState; },
    get sidebarRendered() { return sidebarRendered; },
    emitClick(action, extraDs = {}) {
      const ds = { action, ...extraDs };
      const btn = {
        dataset: ds,
        getAttribute(k) {
          if (!k.startsWith('data-')) return null;
          const key = k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
          return ds[key] !== undefined ? String(ds[key]) : null;
        },
        closest() { return btn; },
        textContent: '',
      };
      assert.ok(pageNode && typeof pageNode.dispatch === 'function', 'click handler registered');
      pageNode.dispatch('click', { target: btn, preventDefault() {} });
    },
    emitSidebarClick(action, extraDs = {}) {
      const ds = { action, ...extraDs };
      const btn = {
        dataset: ds,
        getAttribute(k) {
          if (!k.startsWith('data-')) return null;
          const key = k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
          return ds[key] !== undefined ? String(ds[key]) : null;
        },
        closest() { return btn; },
        textContent: '',
      };
      sidebarList.dispatch('click', { target: btn, preventDefault() {} });
    },
    emitInput(field, value) {
      pageNode.dispatch('input', { target: { getAttribute: k => (k === 'data-field' ? field : null), type: 'text', value } });
    },
    setFieldInput(field, value, type = 'text', checked = false) {
      fieldInputs.push({ type, value, checked, getAttribute: k => (k === 'data-field' ? field : null) });
    },
    cleanup() {
      try { win.BloraSettings?.close?.(); } catch (_) {}
      pageNode.close();
      delete global.window;
      delete global.document;
      delete global.fetch;
      delete global.customElements;
    },
  };
}

function loadFreshModule() {
  const p = require.resolve('./ba-settings.js');
  delete require.cache[p];
  return require(p);
}

function baseRoutes(overrides = []) {
  let list = JSON.parse(JSON.stringify(SAMPLE_ITEMS));
  return [
    {
      method: 'GET', path: '/api/channels',
      reply: () => ({ channels: list }),
    },
    {
      method: 'GET', path: '/api/channels/pairing',
      reply: { pending: [{ channelId: 'fs-1', platform: 'feishu', userId: 'ou_pending', expiresAtMs: 1800000000000 }], approved: [] },
    },
    {
      method: 'PUT', match: p => p === '/api/channels/fs-1',
      reply: body => { list[0] = { ...list[0], config: { ...body, appSecret: null } }; return list[0]; },
    },
    { method: 'POST', path: '/api/channels/fs-1/restart', reply: { ok: true } },
    { method: 'POST', path: '/api/channels/pairing/approve', reply: { approved: true } },
    ...overrides,
  ];
}

async function flush(ms = 40) {
  await new Promise(r => setTimeout(r, ms));
}

test('settings modal opens in channels section, lists items and never renders plaintext secret', async () => {
  const env = makeFakeDialogEnv(baseRoutes());
  try {
    const fresh = loadFreshModule();
    await fresh.open('channels');
    await flush(60);
    assert.ok(env.bodyNode.innerHTML.includes('消息渠道'));
    assert.ok(env.bodyNode.innerHTML.includes('工作飞书'));
    assert.ok(env.bodyNode.innerHTML.includes('运行中'));
    assert.ok(env.bodyNode.innerHTML.includes('ba-settings-pill')); // pending count on pairing subtab
  } finally {
    env.cleanup();
  }
});

test('edit -> change secret -> save sends PUT preserving untouched values and returns to list', async () => {
  const env = makeFakeDialogEnv(baseRoutes());
  try {
    const fresh = loadFreshModule();
    await fresh.open('channels');
    await flush(60);

    env.emitClick('edit-channel', { id: 'fs-1' });
    await flush(20);
    assert.ok(env.bodyNode.innerHTML.includes('编辑渠道'));
    assert.ok(env.bodyNode.innerHTML.includes('readonly'));
    assert.ok(env.bodyNode.innerHTML.includes('abcd…wxyz')); // shown only in placeholder text
    assert.ok(!env.bodyNode.innerHTML.includes('value="abcd…wxyz"')); // never prefilled as value

    // Simulate changing App Secret input without touching other inputs.
    env.emitInput('appSecret', 'brand-new-feishu-secret');
    // Ensure syncFormFromDom sees all field controls matching current state.
    const secretInput = { type: 'password', value: 'brand-new-feishu-secret', getAttribute: k => (k === 'data-field' ? 'appSecret' : null) };
    env.fieldInputs.push(secretInput);

    env.emitClick('save-form');
    await flush(80);

    const put = env.calls.find(c => c.method === 'PUT' && c.path === '/api/channels/fs-1');
    assert.ok(put, 'expected PUT /api/channels/fs-1');
    assert.equal(put.body.appSecret, 'brand-new-feishu-secret');
    assert.equal(put.body.appId, 'cli_123');
    assert.equal(put.body.dmPolicy, 'pairing');
    assert.equal(put.body.permissionMode, 'auto');
    assert.ok(env.bodyNode.innerHTML.includes('消息渠道')); // back to list
  } finally {
    env.cleanup();
  }
});

test('pairing approve button posts userId and refreshes pairing data', async () => {
  const env = makeFakeDialogEnv(baseRoutes());
  try {
    const fresh = loadFreshModule();
    await fresh.open('channels');
    await flush(60);
    env.emitClick('switch-sub', { sub: 'pairing' });
    await flush(30);
    assert.ok(env.bodyNode.innerHTML.includes('ou_pending'));

    env.emitClick('pairing-approve', { channelId: 'fs-1', userId: 'ou_pending' });
    await flush(40);
    const approveCall = env.calls.find(c => c.method === 'POST' && c.path === '/api/channels/pairing/approve');
    assert.ok(approveCall);
    assert.deepEqual(approveCall.body, { channelId: 'fs-1', userId: 'ou_pending' });
  } finally {
    env.cleanup();
  }
});

test('401 responses surface friendly access-token message', async () => {
  const env = makeFakeDialogEnv([
    { method: 'GET', path: '/api/channels', status: 401, reply: { error: 'unauthorized' } },
    { method: 'GET', path: '/api/channels/pairing', status: 401, reply: { error: 'unauthorized' } },
  ]);
  try {
    const fresh = loadFreshModule();
    await fresh.open('channels');
    await flush(60);
    assert.ok(env.bodyNode.innerHTML.includes('访问令牌鉴权'));
  } finally {
    env.cleanup();
  }
});

test('scan QR flow posts start and renders local SVG', async () => {
  const svg = '<?xml version="1.0"?><svg viewBox="0 0 10 10"><path d="M0 0h2v2H0z"/></svg>';
  const env = makeFakeDialogEnv(baseRoutes([
    {
      method: 'POST', path: '/api/channels/weixin/qr/start',
      reply: { loginId: 'login-abc', qrUrl: 'https://liteapp.weixin.qq.com/q/xyz', expiresAtMs: Date.now() + 300000, qrSvg: svg },
    },
    {
      method: 'GET', path: '/api/channels/weixin/qr/login-abc',
      reply: { status: 'wait', qrUrl: 'https://liteapp.weixin.qq.com/q/xyz', qrSvg: svg },
    },
  ]));
  try {
    const fresh = loadFreshModule();
    await fresh.open('channels');
    await flush(60);
    env.emitClick('start-qr', { kind: 'weixin' });
    await flush(60);
    assert.ok(env.bodyNode.innerHTML.includes('微信扫码登录'));
    assert.ok(env.bodyNode.innerHTML.includes('<svg viewBox="0 0 10 10">'));
    assert.ok(!env.bodyNode.innerHTML.includes('<?xml'));
  } finally {
    env.cleanup();
  }
});


test('planStatusPatch updates badges in place only when card id sequence unchanged', () => {
  const next = JSON.parse(JSON.stringify(SAMPLE_ITEMS));
  next[1].state = 'online';
  const currentIds = ['fs-1', 'bb-1'];
  const patches = mod.planStatusPatch(currentIds, next);
  assert.ok(Array.isArray(patches));
  assert.equal(patches.length, 2);
  assert.ok(patches[1].badgeHtml.includes('运行中'));
  assert.ok(!patches[1].badgeHtml.includes('已停止'));

  // Different id order or count -> full re-render needed.
  assert.equal(mod.planStatusPatch(['bb-1', 'fs-1'], next), null);
  assert.equal(mod.planStatusPatch(['fs-1'], next), null);
  assert.equal(mod.planStatusPatch(null, next), null);
});

test('renderListHtml exposes stable card/state hooks for in-place status updates', () => {
  const html = mod.renderListHtml({
    items: SAMPLE_ITEMS, loading: false, notice: null, pairing: { pending: [], approved: [] },
  });
  assert.ok(html.includes('data-channel-card="fs-1"'));
  assert.ok(html.includes('data-state-cell="fs-1"'));
  assert.ok(html.includes('data-error-cell="fs-1" hidden'));
  // 图形化单行渠道卡片：每行只有编辑图标与开关，不再堆叠多个按钮
  assert.ok(html.includes('role="switch"'));
  assert.ok(!html.includes('data-action="restart-channel"'));
  assert.ok(!html.includes('data-action="filter-pairing"'));
});

test('secret visibility toggle does not shadow form field inputs', () => {
  const html = mod.renderFormHtml({
    form: mod.emptyForm('feishu', 'fs-1'),
    formIsEdit: false,
    formPreviews: null,
    busy: '',
    notice: null,
  });
  assert.ok(html.includes('data-secret-field="appSecret"'));
  assert.ok(!html.includes('data-action="toggle-secret" data-field="appSecret"'));
});

test('QQ permission summary, panel, form section and planStatusPatch render all four states', () => {
  const perms = [
    { id: 'qq.group_base', label: '基础事件', status: 'available', code: '1<<25', detail: '已连接' },
    { id: 'qq.interaction_events', label: '互动事件 <script>x</script>', status: 'unavailable', code: '1<<26', detail: '4014 未开通' },
    { id: 'qq.group_full_messages', label: '全量消息', status: 'unknown' },
    { id: 'qq.rich_media', label: '富媒体', status: 'disabled' },
  ];
  const item = {
    config: { id: 'qq-1', platform: 'qq', name: 'QQ 机器人', permissionMode: 'auto', dmPolicy: 'pairing', groupPolicy: 'mention' },
    state: 'online',
    platformPermissions: perms,
  };
  const listHtml = mod.renderListHtml({
    items: [item], loading: false, notice: null, pairing: { pending: [], approved: [] },
  });
  assert.ok(listHtml.includes('data-permission-cell="qq-1"'));
  assert.ok(listHtml.includes('1 可用 · 1 不可用 · 1 未检测 · 1 已关闭'));
  assert.ok(listHtml.includes('data-action="toggle-permissions"'));
  assert.ok(!listHtml.includes('data-permissions-panel'));

  const expanded = mod.renderListHtml({
    items: [item],
    loading: false,
    notice: null,
    pairing: { pending: [], approved: [] },
    expandedPermissions: { 'qq-1': true },
  });
  assert.ok(expanded.includes('data-permissions-panel="qq-1"'));
  assert.ok(!expanded.includes('<script>x</script>'));
  assert.ok(expanded.includes('4014 未开通'));

  const formHtml = mod.renderFormHtml({
    form: mod.formFromStatus(item),
    formIsEdit: true,
    items: [item],
    loading: false,
    notice: null,
  });
  assert.ok(formHtml.includes('data-qq-permissions'));
  assert.ok(formHtml.includes('QQ 平台权限'));
  assert.ok(formHtml.includes('4014 未开通'));

  const collapsedPatches = mod.planStatusPatch(['qq-1'], [item], {});
  assert.ok(collapsedPatches[0].permissionPanelHtml === '');
  const openPatches = mod.planStatusPatch(['qq-1'], [item], { 'qq-1': true });
  assert.ok(openPatches[0].permissionPanelHtml.includes('data-permission-id="qq.group_base"'));
  assert.ok(openPatches[0].permissionSummaryHtml.includes('收起权限'));
});

test('pairing filter by channel only shows rows of that channel and offers clear button', () => {
  const state = {
    items: [{ config: { id: 'fs-1' } }, { config: { id: 'bb-1' } }],
    pairingFilter: 'bb-1',
    notice: null,
    pairing: {
      pending: [
        { channelId: 'fs-1', platform: 'feishu', userId: 'ou_fs_user', expiresAtMs: 1800000000000 },
        { channelId: 'bb-1', platform: 'bluebubbles', userId: '+15550009', expiresAtMs: 1800000000000 },
      ],
      approved: [],
    },
  };
  const filtered = mod.renderPairingHtml(state);
  assert.ok(filtered.includes('+15550009'));
  assert.ok(!filtered.includes('ou_fs_user'));
  assert.ok(filtered.includes('data-action="clear-pairing-filter"'));

  const all = mod.renderPairingHtml({ ...state, pairingFilter: '' });
  assert.ok(all.includes('ou_fs_user'));
});

test('form render marks allowAllUsers highlight class when highlightAllowAll set', () => {
  const html = mod.renderFormHtml({
    form: mod.emptyForm('bluebubbles', 'bb-1'),
    formIsEdit: false,
    formPreviews: null,
    busy: '',
    notice: null,
    highlightAllowAll: true,
  });
  assert.ok(html.includes('ba-settings-attention'));
  // group policy hint specific to BlueBubbles rendered
  assert.ok(html.includes('iMessage 群推荐 mention'));
});

test('QQ official platform card, form fields, sandbox switch and redacted secret handling', () => {
  assert.ok(mod.PLATFORMS.qq);
  assert.strictEqual(mod.PLATFORMS.qq.label, 'QQ 机器人（官方）');
  const picker = mod.renderAddPickerHtml();
  assert.ok(picker.includes('data-platform="qq"'));
  assert.ok(picker.includes('QQ 机器人（官方）'));

  const empty = mod.emptyForm('qq', 'qq-main');
  assert.strictEqual(empty.qqSandbox, false);
  empty.appId = '10200001';
  let payload = mod.buildChannelPayload(empty);
  assert.strictEqual(payload.platform, 'qq');
  assert.strictEqual(payload.domain, 'qq');
  assert.strictEqual(payload.appId, '10200001');
  assert.strictEqual(payload.appSecret, null);
  assert.strictEqual(payload.appSecretPreview, undefined);

  empty.qqSandbox = true;
  payload = mod.buildChannelPayload(empty);
  assert.strictEqual(payload.domain, 'sandbox');

  const loaded = mod.formFromStatus({
    config: { id: 'qq-1', platform: 'qq', enabled: true, appId: '10200001', domain: 'sandbox', groupPolicy: 'mention' },
    appSecretPreview: 'abcd…wxyz',
    state: 'online',
  });
  assert.strictEqual(loaded.qqSandbox, true);
  assert.strictEqual(loaded.appSecret, '');
  assert.strictEqual(mod.buildChannelPayload(loaded).domain, 'sandbox');

  const formHtml = mod.renderFormHtml({ form: loaded, formIsEdit: true, formPreviews: { qq: 'abcd…wxyz' }, busy: '', notice: null });
  assert.ok(formHtml.includes('data-field="appId"'));
  assert.ok(formHtml.includes('data-field="appSecret"'));
  assert.ok(formHtml.includes('data-field="qqSandbox"'));
  assert.ok(formHtml.includes('checked><span>使用 QQ 沙箱环境调试'));
  assert.ok(!formHtml.includes('value="abcd…wxyz"'));
  assert.ok(formHtml.includes('QQ 群只推送 @机器人的消息'));

  const listHtml = mod.renderListHtml({
    items: [{ config: loadedToCfg(loaded), appSecretPreview: 'abcd…wxyz', state: 'online' }],
    loading: false, notice: null, pairing: { pending: [], approved: [] },
  });
  function loadedToCfg(f) {
    return { id: f.id, platform: 'qq', enabled: f.enabled, appId: f.appId, domain: 'sandbox', groupPolicy: f.groupPolicy };
  }
  assert.ok(listHtml.includes('QQ 机器人（官方）'));
  assert.ok(listHtml.includes('沙箱环境'));
  assert.ok(listHtml.includes('App 10200001'));
  assert.ok(!listHtml.includes('start-qr'));
});

test('open() renders settings as a page with sidebar pagination and back chrome', async () => {
  const env = makeFakeDialogEnv(baseRoutes());
  try {
    const fresh = loadFreshModule();
    const modal = await fresh.open('channels');
    assert.ok(modal, 'open() must return a settings page controller');
    assert.equal(modal.element, env.root);
    await flush(60);
    assert.equal(global.window.BloraSettings.isOpen(), true);
    assert.ok(env.bodyNode.innerHTML.includes('消息渠道'));
    assert.ok(env.sidebarList.innerHTML.includes('ba-settings-nav'));
    assert.ok(env.sidebarList.innerHTML.includes('data-section="channels"'));
    assert.equal(env.sidebarState.section, 'channels');
    env.emitSidebarClick('switch-section', { section: 'about' });
    await flush(20);
    assert.equal(env.sidebarState.section, 'about');
    assert.ok(env.bodyNode.innerHTML.includes('关于'));
    fresh.close();
    await flush(20);
    assert.equal(global.window.BloraSettings.isOpen(), false);
    assert.ok(env.sidebarRendered >= 1);
  } finally {
    env.cleanup();
  }
});

test('group authorization page renders pending/approved rows with member scope selectors and safe defaults', () => {
  const html = mod.renderGroupAuthHtml({
    items: [{ config: { id: 'qq-main' } }],
    notice: null,
    pairing: { pending: [{}, {}], approved: [] },
    groups: {
      pending: [{ channelId: 'qq-main', platform: 'qq', groupId: 'G_OPEN_1', status: 'pending', memberScope: 'authorized', requesterId: 'U1', requesterName: '小明', createdAtMs: 1000 }],
      approved: [{ channelId: 'qq-main', platform: 'qq', groupId: 'G_OPEN_2', status: 'approved', memberScope: 'all', requesterId: 'U2', createdAtMs: 2000 }],
    },
  });
  assert.ok(html.includes('data-sub="groups"'));
  assert.ok(html.includes('data-action="group-approve" data-channel-id="qq-main" data-group-id="G_OPEN_1"'));
  // Pending row defaults its select to "authorized" (safe default), NOT "all"
  const pendingSelect = html.match(/data-group-approve-scope="qq-main\|G_OPEN_1"[^]*?<\/select>/)[0];
  assert.ok(pendingSelect.includes('value="authorized" selected'));
  assert.ok(!pendingSelect.includes('value="all" selected'));
  // Approved "all" row shows "所有人可用" selected and exposes scope-save
  assert.ok(html.includes('data-action="group-scope-save" data-channel-id="qq-main" data-group-id="G_OPEN_2"'));
  assert.ok(html.includes('value="all" selected'));
  assert.ok(html.includes('不是数字 QQ 群号') || html.includes('不是 QQ 群号'));
  assert.ok(html.includes('工具审批（/approve、/deny）始终仅限私聊已授权用户'));
  // Also works when groups snapshot omitted (older controller tests)
  const fallback = mod.renderGroupAuthHtml({ items: [], notice: null, pairing: { pending: [], approved: [] } });
  assert.ok(fallback.includes('当前没有待批准的群申请'));
});

test('new-session defaults group renders in nav and body with escaped values and star spinner', () => {
  assert.equal(mod.normalizeOpenArg('new-session'), 'new-session');
  assert.equal(mod.normalizeOpenArg('newSession'), 'new-session');
  assert.equal(mod.normalizeOpenArg({ section: 'new-session' }), 'new-session');
  assert.equal(mod.normalizeOpenArg('about'), 'about');
  assert.equal(mod.normalizeOpenArg('bogus'), 'channels');

  const navAbout = mod.renderNav({ section: 'about', pairing: { pending: [] } });
  assert.match(navAbout, /data-active="true" data-action="switch-section" data-section="about"/);
  const nav = mod.renderNav({ section: 'new-session', pairing: { pending: [] } });
  assert.ok(nav.includes('新对话默认'));
  assert.match(nav, /data-active="true" data-action="switch-section" data-section="new-session"/);
  assert.match(nav, /data-active="false" data-action="switch-section" data-section="channels"/);

  const html = mod.renderNewSessionHtml({
    newSession: {
      mode: 'agent',
      permission: 'acceptEdits',
      model: 'crewrouter::gpt-5',
      models: [{ id: 'crewrouter::gpt-5', provider_id: 'crewrouter', model_id: 'gpt-5', provider: '<b>CR</b>', name: 'GPT-5' }],
    },
    notice: null,
  });
  assert.ok(html.includes('新对话默认'));
  assert.ok(html.includes('data-new-session-field="model"'));
  assert.ok(html.includes('data-new-session-field="mode"'));
  assert.ok(html.includes('data-new-session-field="permission"'));
  assert.ok(html.includes('<option value="agent" selected>'));
  assert.ok(html.includes('<option value="acceptEdits" selected>'));
  assert.ok(html.includes('<option value="crewrouter::gpt-5" selected>'));
  assert.ok(html.includes('&lt;b&gt;CR&lt;/b&gt;'));
  assert.ok(!html.includes('<b>CR</b>'));
  assert.ok(!/[⠋-⣿]/u.test(html));

  const bodyHtml = mod.renderBody({ section: 'new-session', newSession: { mode: '', permission: '', model: '', models: [] }, notice: null });
  assert.ok(bodyHtml.includes('新对话默认'));
});

test('new-session model options prefer human labels and shorten opaque CrewRouter ids', () => {
  const html = mod.renderNewSessionHtml({
    newSession: {
      mode: '',
      permission: '',
      model: 'crewrouter::66e8df01-b487-4859-89cd-c4710e93cc02',
      models: [
        {
          id: 'crewrouter::66e8df01-b487-4859-89cd-c4710e93cc02',
          provider_id: 'crewrouter',
          model_id: '66e8df01-b487-4859-89cd-c4710e93cc02',
          provider: 'CrewRouter',
          name: 'deepseek-v4.1-flash',
        },
      ],
    },
    notice: null,
  });
  assert.ok(html.includes('deepseek-v4.1-flash'));
  assert.ok(!html.includes('CrewRouter / 66e8df01-b487-4859-89cd-c4710e93cc02'));

  const fallback = mod.renderNewSessionHtml({
    newSession: {
      mode: '',
      permission: '',
      model: 'crewrouter::11111111-2222-3333-4444-555555555555',
      models: [],
    },
    notice: null,
  });
  assert.ok(fallback.includes('crewrouter / 11111111…（当前配置）'));
  assert.ok(!fallback.includes('11111111-2222-3333-4444-555555555555（当前配置）'));
});

test('new-session settings section loads preferences and models, saves and resets', async () => {
  let stored = {
    reduce_motion: false,
    message_roles: true,
    onboarding_version: 0,
    new_session_mode: 'agent',
    new_session_permission_mode: 'acceptEdits',
    new_session_provider: 'crewrouter',
    new_session_model: 'gpt-5',
  };
  const routes = baseRoutes([
    {
      method: 'GET', path: '/api/tui/preferences',
      reply: () => stored,
    },
    {
      method: 'POST', path: '/api/tui/preferences',
      reply: (body) => {
        const provider = body.new_session_provider || '';
        const rawModel = body.new_session_model || '';
        stored = {
          ...stored,
          new_session_mode: body.new_session_mode || '',
          new_session_permission_mode: body.new_session_permission_mode || '',
          new_session_provider: rawModel && !provider && rawModel.includes('/') ? rawModel.split('/')[0] : provider,
          new_session_model: rawModel.includes('/') && !provider ? rawModel.split('/').slice(1).join('/') : rawModel,
        };
        return stored;
      },
    },
    {
      method: 'GET', path: '/api/user/models',
      reply: [
        { id: 'crewrouter::gpt-5', provider_id: 'crewrouter', model_id: 'gpt-5', provider: 'CrewRouter', name: 'GPT-5' },
        { id: 'openai::gpt-4', provider_id: 'openai', model_id: 'gpt-4', provider: 'OpenAI', name: 'GPT-4' },
      ],
    },
  ]);
  const env = makeFakeDialogEnv(routes);
  try {
    const fresh = loadFreshModule();
    await fresh.open('new-session');
    await flush(80);
    assert.ok(env.bodyNode.innerHTML.includes('新对话默认'));
    assert.ok(env.bodyNode.innerHTML.includes('GPT-5'));
    assert.ok(env.bodyNode.innerHTML.includes('<option value="agent" selected>'));

    env.nsInputs.push(
      { value: 'openai::gpt-4', getAttribute: k => (k === 'data-new-session-field' ? 'model' : null) },
      { value: 'work', getAttribute: k => (k === 'data-new-session-field' ? 'mode' : null) },
      { value: 'plan', getAttribute: k => (k === 'data-new-session-field' ? 'permission' : null) },
    );
    env.emitClick('save-new-session');
    await flush(80);
    const posts = env.calls.filter(c => c.method === 'POST' && c.path === '/api/tui/preferences');
    assert.equal(posts.length, 1);
    assert.deepEqual(posts[0].body, {
      new_session_mode: 'work',
      new_session_permission_mode: 'plan',
      new_session_provider: 'openai',
      new_session_model: 'gpt-4',
    });
    assert.ok(env.bodyNode.innerHTML.includes('已保存「新对话默认」设置'));

    env.emitClick('reset-new-session');
    await flush(80);
    const posts2 = env.calls.filter(c => c.method === 'POST' && c.path === '/api/tui/preferences');
    assert.equal(posts2.length, 2);
    assert.deepEqual(posts2[1].body, {
      new_session_mode: '',
      new_session_permission_mode: '',
      new_session_provider: '',
      new_session_model: '',
    });
  } finally {
    env.cleanup();
  }
});

test('updates section renders staged version, mode/channel selects and safe links', () => {
  const state = {
    section: 'updates',
    pairing: { pending: [] },
    notice: null,
    updates: {
      status: {
        current_version: '27.0.0',
        config: { mode: 'staged', channel: 'beta', check_interval_hours: 6 },
        install_method: { label: 'npm（版本目录隔离切换）', kind: 'npm', can_auto_apply: true },
        runtime: {
          staged_version: '27.1.0',
          available_version: '27.1.0',
          release_url: 'https://github.com/BloretCrew/Blora-Agent/releases/tag/v27.1.0',
          last_checked_at: 1798400000,
        },
        supports_apply: true,
      },
      busy: '',
      error: null,
      notice: '自动更新配置已保存',
      confirmAction: null,
    },
  };
  const nav = mod.renderNav(state);
  assert.ok(nav.includes('data-section="updates"'));
  assert.ok(nav.includes('data-active="true"'));
  const html = mod.renderBody(state);
  assert.ok(html.includes('data-updates-section'));
  assert.ok(html.includes('27.1.0 已下载校验完成'));
  assert.ok(html.includes('rel="noopener noreferrer"'));
  assert.ok(html.includes('data-update-field="mode"'));
  assert.ok(html.includes('data-update-field="channel"'));
  assert.ok(html.includes('value="beta" selected'));
  assert.ok(html.includes('data-action="update-apply"'));
});

test('updates section escapes malicious release URLs and supports off/notify modes', () => {
  const state = {
    section: 'updates',
    pairing: { pending: [] },
    updates: {
      status: {
        current_version: '27.0.0',
        config: { mode: 'off', channel: 'stable', check_interval_hours: 12 },
        install_method: { label: '桌面安装包', kind: 'desktop_bundle', can_auto_apply: false },
        runtime: { available_version: '28.0.0', release_url: 'javascript:alert(1)' },
        supports_apply: false,
      },
      busy: 'check',
      confirmAction: 'apply',
    },
  };
  const html = mod.renderUpdatesHtml(state);
  assert.ok(!html.includes('href="javascript:'));
  assert.ok(html.includes('data-star-slot'));
  assert.ok(html.includes('再次点击确认执行'));
  assert.ok(html.includes('当前安装方式不支持原地自动切换'));
  assert.ok(html.includes('关闭自动更新'));
});
