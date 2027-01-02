// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const sl = require('./ba-snowluma.js');
const settings = require('./ba-settings.js');

test('ba-snowluma uses star spinner and renders all seven wizard steps', () => {
  assert.deepEqual(sl.STAR_SEQUENCE, settings.STAR_SEQUENCE);
  const baseStatus = {
    installed: false,
    running: false,
    platform: { os: 'linux', arch: 'x86_64', nativeSupported: true },
    node: { available: true, version: 'v24.22.1' },
    docker: { available: true },
    ports: { webui: false, http: false, ws: false },
    webuiUrl: 'http://127.0.0.1:5099',
    webuiPassword: 'BaAbcdefgh123#xyz',
  };
  for (let step = 1; step <= 7; step += 1) {
    const html = sl.renderBody({
      mode: 'wizard',
      step,
      form: sl.initialForm(),
      status: baseStatus,
      job: { state: 'completed', progress: 100, message: '完成' },
      logs: ['SnowLuma starting'],
      testResult: { ok: true, hint: '已连接' },
    });
    assert.ok(html.includes('ba-sl-wizard'), 'step ' + step + ' renders wizard');
    assert.ok(!/[⠋-⣿]/u.test(html), 'step ' + step + ' has no braille spinner');
  }
});

test('snowluma install payload and step validation enforce consent and fields', () => {
  const form = sl.initialForm();
  assert.ok(sl.validateWizardStep(2, form).includes('同意'));
  form.acceptEula = true;
  form.acceptPrivacy = true;
  assert.equal(sl.validateWizardStep(2, form), null);
  assert.ok(sl.validateWizardStep(3, Object.assign({}, form, { token: 'short' })).includes('16'));
  const payload = sl.buildInstallPayload(Object.assign(form, {
    mode: 'http-webhook',
    channelId: 'sl-qq',
    httpPort: 3123,
    groupPolicy: 'mention',
    localPackage: '/tmp/snowluma.tar.gz',
  }));
  assert.equal(payload.mode, 'http-webhook');
  assert.equal(payload.channelId, 'sl-qq');
  assert.equal(payload.httpPort, 3123);
  assert.equal(payload.localPackage, '/tmp/snowluma.tar.gz');
  assert.equal(payload.acceptEula, true);
  assert.equal(payload.acceptPrivacy, true);
  assert.equal(payload.token, null);
  assert.equal(payload.statusCommandEnabled, true);
  assert.equal(sl.buildInstallPayload(Object.assign({}, form, { statusCommandEnabled: false })).statusCommandEnabled, false);
  const disabledForm = sl.formFromStatus({ statusCommandEnabled: false });
  assert.equal(disabledForm.statusCommandEnabled, false);
});

test('settings page integrates snowluma platform, form, and deploy section', () => {
  assert.ok(settings.PLATFORMS.snowluma);
  assert.equal(settings.normalizeOpenArg('snowluma'), 'snowluma');
  const picker = settings.renderAddPickerHtml();
  assert.ok(picker.includes('data-platform="snowluma"'));
  assert.ok(picker.includes('snowluma-wizard'));

  const form = settings.emptyForm('snowluma', 'sl-1');
  form.token = 'tok1234567890abcdef';
  const payload = settings.buildChannelPayload(form);
  assert.equal(payload.platform, 'snowluma');
  assert.equal(payload.token, 'tok1234567890abcdef');
  assert.equal(payload.connectionMode, 'websocket');

  const formHtml = settings.renderFormHtml({
    form,
    formIsEdit: false,
    formPreviews: { snowluma: 'tok1…cdef' },
    items: [],
  });
  assert.ok(formHtml.includes('data-field="connectionMode"'));
  assert.ok(formHtml.includes('部署向导'));

  const body = settings.renderBody({ section: 'snowluma', snowluma: { mode: 'panel', status: {}, logs: [] } });
  assert.ok(body.includes('data-sl-panel'));
  const nav = settings.renderNav({ section: 'snowluma', pairing: { pending: [] } });
  assert.ok(nav.includes('data-section="snowluma"'));
});

test('snowluma panel and completion steps expose one-click auto-login URL', () => {
  const status = {
    installed: true,
    running: true,
    webuiUrl: 'http://127.0.0.1:5107',
    webuiAutoLoginUrl: 'http://127.0.0.1:5107/blora-login.html#dGVzdA',
  };
  const panel = sl.renderPanel({ status, logs: [] });
  assert.ok(panel.includes('打开 SnowLuma WebUI（自动登录）'));
  assert.ok(panel.includes('data-auto-url="http://127.0.0.1:5107/blora-login.html#dGVzdA"'));
  assert.ok(panel.includes('data-sl-action="toggle-status-command"'));
  const disabledPanel = sl.renderPanel({ status: Object.assign({}, status, { statusCommandEnabled: false }), logs: [] });
  assert.ok(disabledPanel.includes('已关闭'));
  assert.ok(disabledPanel.includes('data-enabled="true"'));
  const done = sl.renderBody({ mode: 'wizard', step: 7, form: sl.initialForm(), status });
  assert.ok(done.includes('data-auto-url="http://127.0.0.1:5107/blora-login.html#dGVzdA"'));
});

test('snowluma panel renders diagnosis and filters hook noise from logs', () => {
  const status = {
    installed: true,
    running: true,
    diagnosis: 'SnowLuma 运行中，QQ 客户端正在启动并等待登录界面就绪（通常数秒）',
    qqRuntime: { managed: true, qqInstalled: true, qrLoginUrl: null },
  };
  const panel = sl.renderPanel({
    status,
    logs: [
      '02:50:37 INFO [App] SnowLuma starting',
      '02:50:46 WARN [Hook] account watch root failed: PID=999999 err=ESRCH',
      '02:50:46 WARN [QQHook.Runtime] Client private-message reporting is unavailable: PID=1 status=-1 reason=2',
      '02:50:47 INFO [WebUI] listening http://127.0.0.1:5099',
    ],
  });
  assert.ok(panel.includes('data-sl-diagnosis'));
  assert.ok(panel.includes('QQ 客户端正在启动并等待登录界面就绪'));
  assert.ok(panel.includes('SnowLuma starting'));
  assert.ok(panel.includes('WebUI] listening'));
  assert.ok(!panel.includes('account watch root failed'));
  assert.ok(!panel.includes('private-message reporting is unavailable'));
});
