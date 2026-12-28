// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const mod = require('./ba-group.js');

test('group page helpers expose labels, online visibility and settings payload', () => {
  assert.equal(mod.modeLabel('mention'), '仅 @ 模式');
  assert.equal(mod.modeLabel('observe'), '观察模式');
  assert.equal(mod.modeLabel('proactive'), '主动模式');
  assert.equal(mod.modeLabel('unknown'), '仅 @ 模式');
  assert.equal(mod.isQqOnline({ online: true }), true);
  assert.equal(mod.isQqOnline({ online: false }), false);
  assert.equal(mod.isQqOnline(null), false);
  assert.deepEqual(mod.parseList('a, b\nc，d\n '), ['a', 'b', 'c', 'd']);
  assert.equal(mod.parseOptionalInt(' 12 '), 12);
  assert.equal(mod.parseOptionalInt(''), null);
  assert.equal(mod.parseOptionalInt('abc'), null);

  assert.deepEqual(
    mod.buildSettingsPatch({
      groupMode: 'proactive',
      proactiveMinIntervalSecs: 60,
      proactiveMaxPerHour: 3,
      quietHours: '',
      wakeKeywords: ['总结'],
      wakeAliases: [],
      allowAtAll: true,
      wakeClassifierProvider: '',
      wakeClassifierModel: 'mini',
      patrolIntervalSecs: 0,
    }),
    {
      groupMode: 'proactive',
      proactiveMinIntervalSecs: 60,
      proactiveMaxPerHour: 3,
      quietHours: '',
      wakeKeywords: ['总结'],
      wakeAliases: [],
      allowAtAll: true,
      wakeClassifierProvider: '',
      wakeClassifierModel: 'mini',
      patrolIntervalSecs: 0,
    }
  );

  const meta = mod.formatTimelineMeta({
    mentionedBot: true,
    consumedAt: null,
    replyToMessageId: 'm0',
    messageId: 'm1',
  });
  assert.ok(meta.includes('@机器人'));
  assert.ok(meta.includes('未读'));
  assert.ok(meta.includes('m1'));
});

test('groupPermissionsFor and renderGroupPermissionsHtml render group permission items safely', () => {
  const status = {
    channels: [{
      id: 'qq-1',
      groupPermissions: {
        G1: [
          { id: 'qq.group.recv_scope', label: '群聊全量消息', status: 'available', detail: '全部消息' },
          { id: 'qq.group.proactive', label: '主动消息 <img src=x>', status: 'unavailable', detail: '未开启' },
        ],
      },
    }],
  };
  const perms = mod.groupPermissionsFor(status, 'qq-1', 'G1');
  assert.equal(perms.length, 2);
  assert.deepEqual(mod.groupPermissionsFor(status, 'qq-1', 'MISSING'), []);
  assert.deepEqual(mod.groupPermissionsFor(null, 'qq-1', 'G1'), []);

  const html = mod.renderGroupPermissionsHtml(perms);
  assert.ok(html.includes('data-group-permission-id="qq.group.recv_scope"'));
  assert.ok(html.includes('可用'));
  assert.ok(html.includes('不可用'));
  assert.ok(!html.includes('<img src=x>'));
  assert.ok(html.includes('&lt;img src=x&gt;'));

  const emptyHtml = mod.renderGroupPermissionsHtml([]);
  assert.ok(emptyHtml.includes('尚未同步群内权限'));
});
