// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

global.window = {
  addEventListener() {},
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
};
global.document = {
  addEventListener() {},
  getElementById: () => null,
  querySelector: () => null,
};

const page = require('./blora-agent.js') || global.window.BloraAgentPage;

function encode(name, id, body) {
  const meta = JSON.stringify({ name, id, platform: 'qq', chat_type: 'group' });
  return `<im-meta>${meta}</im-meta>\n${body}`;
}

test('IM sender envelope parses per-sender segments and renders distinct escaped badges', () => {
  const helper = global.window.BloraAgentPage.imSender;
  assert.ok(helper, 'imSender helper exposed');

  const merged = `${encode('小明', 'OPENID_A', '大家好')} \n ${encode('小红 "<script>"', 'OPENID_B', '你好呀\n第二行')}`;
  const segs = helper.parse(merged);
  assert.ok(segs, 'segments parsed');
  assert.equal(segs.length, 2);
  assert.equal(segs[0].name, '小明');
  assert.equal(segs[0].body, '大家好');
  assert.equal(segs[1].name, '小红 "<script>"');
  assert.equal(segs[1].body, '你好呀\n第二行');

  for (const s of segs) {
    assert.ok(s.colorSlot >= 0 && s.colorSlot < 5);
    assert.equal(s.colorSlot, helper.colorSlot(s.name === '小红 "<script>"' ? '小红 "<script>"' : s.name));
  }

  const esc = s => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const html = helper.html(segs, esc);
  assert.ok(html.includes('小明'));
  assert.ok(html.includes('ba-im-avatar'));
  assert.ok(html.includes('第二行'));
  assert.ok(!html.includes('<im-meta>'));
  assert.ok(!html.includes('<script>'));
  assert.ok(html.includes('&lt;script&gt;'));

  // Plain local user messages are untouched.
  assert.equal(helper.parse('普通对话 <im-meta> 只是正文'), null);
  assert.equal(helper.parse('<im-meta>{bad}</im-meta>正文'), null);
});
