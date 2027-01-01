// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

/*
 * Blora Web 设置中心（含 IM 渠道图形配置）。
 * - 左侧分类栏 + 右侧卡片式内容区，全部通过 /api/channels* 管理接口操作。
 * - 二维码使用后端本地生成的 SVG（qrSvg），绝不把登录链接交给第三方二维码服务。
 * - 所有加载/等待状态统一使用与 TUI 相同的 SPINNER 星序列（ping-pong）。
 */
(function () {
  'use strict';

  // 与 crates/blora-tui/src/view.rs 的 SPINNER 完全一致（20 个星字符来回摆动）。
  const STAR_SEQUENCE = [
    '✦', '✧', '✩', '✪', '✫', '✬', '✭', '✮', '✯', '✰',
    '✴', '✵', '✶', '✷', '✸', '✹', '✺', '✻', '✼', '✽',
  ];

  const PLATFORMS = {
    weixin: {
      label: '个人微信',
      badge: '微',
      tone: '#278a52',
      desc: '扫码登录',
    },
    feishu: {
      label: '飞书 / Lark',
      badge: '飞',
      tone: '#3370ff',
      desc: '扫码创建应用',
    },
    wecom: {
      label: '企业微信 AI Bot',
      badge: '企',
      tone: '#1677ff',
      desc: 'Bot ID + Secret',
    },
    bluebubbles: {
      label: 'iMessage (BlueBubbles)',
      badge: 'iM',
      tone: '#34aadc',
      desc: '需 Mac 上的 BlueBubbles',
    },
    qq: {
      label: 'QQ 机器人（官方）',
      badge: 'Q',
      tone: '#12b7f5',
      desc: 'AppID + AppSecret',
    },
    snowluma: {
      label: 'SnowLuma (QQ OneBot)',
      badge: 'SL',
      tone: '#7c5cff',
      desc: 'QQ 原生会话',
    },
  };

  const PERMISSION_MODES = [
    { value: 'auto', label: '自动模式（推荐）' },
    { value: 'ask', label: '每次询问' },
    { value: 'default', label: '默认确认' },
    { value: 'acceptEdits', label: '允许编辑' },
    { value: 'plan', label: '计划（只读）' },
    { value: 'yolo', label: '全自动' },
  ];

  const DM_POLICIES = [
    { value: 'pairing', label: '配对码审批（推荐）' },
    { value: 'allowlist', label: '仅白名单用户' },
    { value: 'open', label: '开放私聊' },
    { value: 'disabled', label: '关闭私聊' },
  ];

  const GROUP_POLICIES = [
    { value: 'disabled', label: '不响应群聊' },
    { value: 'mention', label: '群内 @ 机器人即可对话' },
    { value: 'allowlist', label: '仅白名单成员可用' },
    { value: 'pairing', label: '群成员需配对审批' },
    { value: 'open', label: '群内完全开放' },
  ];

  function escapeHtml(value) {
    return String(value == null ? '' : value)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function starChar(tick) {
    const count = STAR_SEQUENCE.length;
    const period = 2 * (count - 1);
    const step = (((Number(tick) || 0) % period) + period) % period;
    return STAR_SEQUENCE[step < count ? step : period - step];
  }

  function starHtml() {
    return '<span data-star-slot aria-hidden="true">' + STAR_SEQUENCE[0] + '</span>';
  }

  function stateBadge(state) {
    switch (String(state || '').toLowerCase()) {
      case 'online': return { label: '运行中', tone: 'ok', busy: false };
      case 'starting': return { label: '启动中', tone: 'busy', busy: true };
      case 'reconnecting': return { label: '重连中', tone: 'busy', busy: true };
      case 'error': return { label: '异常', tone: 'danger', busy: false };
      default: return { label: '已停止', tone: 'muted', busy: false };
    }
  }

  const PERMISSION_STATUS_META = {
    available: { label: '可用', tone: 'ok' },
    unavailable: { label: '不可用', tone: 'danger' },
    unknown: { label: '未检测', tone: 'busy' },
    disabled: { label: '已关闭', tone: 'muted' },
  };

  function permissionStatusMeta(status) {
    return PERMISSION_STATUS_META[String(status || '').toLowerCase()] || { label: '未检测', tone: 'muted' };
  }

  function renderPermissionBadge(status) {
    const meta = permissionStatusMeta(status);
    return '<span class="ba-settings-badge ba-settings-permission-badge" data-tone="' + meta.tone
      + '" data-permission-status="' + escapeHtml(String(status || '').toLowerCase()) + '">'
      + escapeHtml(meta.label) + '</span>';
  }

  function permissionCounts(perms) {
    const counts = { available: 0, unavailable: 0, unknown: 0, disabled: 0 };
    for (const perm of (perms || [])) {
      const key = String((perm && perm.status) || 'unknown').toLowerCase();
      if (key in counts) counts[key] += 1;
      else counts.unknown += 1;
    }
    return counts;
  }

  function permissionSummaryText(perms) {
    if (!Array.isArray(perms) || !perms.length) return '未检测';
    const counts = permissionCounts(perms);
    const parts = [counts.available + ' 可用'];
    if (counts.unavailable) parts.push(counts.unavailable + ' 不可用');
    if (counts.unknown) parts.push(counts.unknown + ' 未检测');
    if (counts.disabled) parts.push(counts.disabled + ' 已关闭');
    return parts.join(' · ');
  }

  function renderPermissionList(perms) {
    if (!Array.isArray(perms) || !perms.length) {
      return '<p class="ba-settings-muted">暂无平台权限数据（渠道尚未连接或该平台暂不支持）。</p>';
    }
    return '<div class="ba-settings-permission-list">' + perms.map(perm => {
      const p = perm || {};
      const meta = permissionStatusMeta(p.status);
      const code = p.code ? '<code>' + escapeHtml(p.code) + '</code>' : '';
      const detail = p.detail ? '<div class="ba-settings-permission-row__detail">' + escapeHtml(p.detail) + '</div>' : '';
      return '<div class="ba-settings-permission-row" data-permission-id="' + escapeHtml(p.id || '') + '">'
        + '<div class="ba-settings-permission-row__head">'
        + renderPermissionBadge(p.status)
        + '<strong>' + escapeHtml(p.label || p.id || '') + '</strong>'
        + code
        + '</div>'
        + detail
        + '</div>';
    }).join('') + '</div>';
  }

  function cardPermissionSummaryHtml(item, expanded) {
    const cfg = (item && item.config) || {};
    const perms = (item && item.platformPermissions) || [];
    if (cfg.platform !== 'qq' && !perms.length) return '';
    const id = escapeHtml(cfg.id || '');
    const summary = escapeHtml(permissionSummaryText(perms));
    const toggle = perms.length
      ? ' <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="toggle-permissions" data-id="' + id + '">'
        + (expanded ? '收起权限' : '查看权限') + '</button>'
      : '';
    return '平台权限：' + summary + toggle;
  }

  function cardPermissionPanelHtml(item) {
    const perms = (item && item.platformPermissions) || [];
    if (!perms.length) return '';
    return renderPermissionList(perms);
  }

  function planStatusPatch(currentDomIds, nextItems, expandedPermissions) {
    const ids = (nextItems || []).map(item => (item.config && item.config.id) || '');
    if (!Array.isArray(currentDomIds) || currentDomIds.length !== ids.length) return null;
    for (let i = 0; i < ids.length; i += 1) {
      if (currentDomIds[i] !== ids[i]) return null;
    }
    const expandedMap = expandedPermissions || {};
    return (nextItems || []).map(item => {
      const id = (item.config && item.config.id) || '';
      const expanded = Boolean(expandedMap[id]);
      return {
        id,
        badgeHtml: renderBadge(stateBadge(item.state)),
        errorHtml: item.lastError ? escapeHtml(item.lastError) : '',
        permissionSummaryHtml: cardPermissionSummaryHtml(item, expanded),
        permissionPanelHtml: expanded ? cardPermissionPanelHtml(item) : '',
      };
    });
  }

  function cleanSvg(svg) {
    if (!svg || typeof svg !== 'string') return '';
    if (!svg.includes('<svg') || svg.includes('<script')) return '';
    return svg.replace(/^<\?xml[^>]*\?>\s*/i, '').trim();
  }

  function parseListText(text) {
    const seen = new Set();
    const out = [];
    for (const part of String(text || '').split(/[,，\n;；\s]+/)) {
      const item = part.trim();
      if (item && !seen.has(item)) {
        seen.add(item);
        out.push(item);
      }
    }
    return out;
  }

  function parseMentions(text) {
    return String(text || '')
      .split(/[,，\n]+/)
      .map(s => s.trim())
      .filter(Boolean);
  }

  function nonEmptyOrNull(value) {
    const s = String(value == null ? '' : value).trim();
    return s ? s : null;
  }

  function uniqueChannelId(platform, items) {
    const existing = new Set((items || []).map(item => (item.config && item.config.id) || item.id || ''));
    const base = platform + '-main';
    if (!existing.has(base)) return base;
    let n = 2;
    while (existing.has(platform + '-' + n)) n += 1;
    return platform + '-' + n;
  }

  function emptyForm(platform, id) {
    return {
      id: id || platform + '-main',
      platform,
      name: '',
      enabled: true,
      workspace: '',
      permissionMode: 'auto',
      dmPolicy: 'pairing',
      groupPolicy: 'disabled',
      allowAllUsers: false,
      allowedUsersText: '',
      groupAllowedIdsText: '',
      requireMention: true,
      accountId: '',
      baseUrl: '',
      splitMultiline: false,
      appId: '',
      domain: 'feishu',
      botId: '',
      serverUrl: '',
      webhookBaseUrl: '',
      webhookListen: '',
      mentionPatternsText: '',
      qqSandbox: false,
      // Secrets always start empty in the editor; empty means "keep existing".
      token: '',
      appSecret: '',
      secret: '',
      password: '',
    };
  }

  function formFromStatus(item) {
    const cfg = (item && item.config) || {};
    const base = emptyForm(cfg.platform || 'feishu', cfg.id || '');
    return {
      ...base,
      id: cfg.id || base.id,
      platform: cfg.platform || base.platform,
      name: cfg.name || '',
      enabled: cfg.enabled !== false,
      workspace: cfg.workspace || '',
      permissionMode: cfg.permissionMode || 'auto',
      dmPolicy: cfg.dmPolicy || 'pairing',
      groupPolicy: cfg.groupPolicy || 'disabled',
      allowAllUsers: Boolean(cfg.allowAllUsers),
      allowedUsersText: (cfg.allowedUsers || []).join(', '),
      groupAllowedIdsText: (cfg.groupAllowedIds || []).join(', '),
      requireMention: cfg.requireMention !== false,
      accountId: cfg.accountId || '',
      baseUrl: cfg.baseUrl || '',
      splitMultiline: Boolean(cfg.splitMultiline),
      appId: cfg.appId || '',
      domain: cfg.domain === 'lark' ? 'lark' : 'feishu',
      qqSandbox: cfg.domain === 'sandbox',
      botId: cfg.botId || '',
      serverUrl: cfg.serverUrl || '',
      webhookBaseUrl: cfg.webhookBaseUrl || '',
      webhookListen: cfg.webhookListen || '',
      websocketUrl: cfg.websocketUrl || '',
      connectionMode: cfg.connectionMode || 'websocket',
      mentionPatternsText: (cfg.mentionPatterns || []).join(', '),
      // Never prefill with masked previews.
      token: '',
      appSecret: '',
      secret: '',
      password: '',
    };
  }

  function validateFormClient(form) {
    const id = String(form.id || '').trim();
    if (!/^[A-Za-z0-9_-]{1,64}$/.test(id)) {
      return '渠道 ID 只能包含字母、数字、-、_（1~64 位）。';
    }
    if (form.platform === 'snowluma' && String(form.token || '').trim().length > 0 && String(form.token || '').trim().length < 16) {
      return 'SnowLuma accessToken 长度至少 16 个字符。';
    }
    if ((form.dmPolicy === 'open' || form.groupPolicy === 'open') && !form.allowAllUsers) {
      return '私聊或群聊设为 open 时，必须同时勾选“允许所有用户”（请确认你确实希望公开使用）。';
    }
    return null;
  }

  function buildChannelPayload(form) {
    return {
      id: String(form.id || '').trim(),
      platform: form.platform,
      name: nonEmptyOrNull(form.name),
      enabled: Boolean(form.enabled),
      workspace: nonEmptyOrNull(form.workspace),
      permissionMode: form.permissionMode || 'auto',
      dmPolicy: form.dmPolicy || 'pairing',
      groupPolicy: form.groupPolicy || 'disabled',
      allowAllUsers: Boolean(form.allowAllUsers),
      allowedUsers: parseListText(form.allowedUsersText),
      groupAllowedIds: parseListText(form.groupAllowedIdsText),
      requireMention: Boolean(form.requireMention),
      accountId: nonEmptyOrNull(form.accountId),
      token: nonEmptyOrNull(form.token),
      baseUrl: nonEmptyOrNull(form.baseUrl),
      splitMultiline: Boolean(form.splitMultiline),
      appId: nonEmptyOrNull(form.appId),
      appSecret: nonEmptyOrNull(form.appSecret),
      domain: form.platform === 'qq' ? (form.qqSandbox ? 'sandbox' : 'qq') : (form.domain === 'lark' ? 'lark' : 'feishu'),
      botId: nonEmptyOrNull(form.botId),
      secret: nonEmptyOrNull(form.secret),
      serverUrl: nonEmptyOrNull(form.serverUrl),
      password: nonEmptyOrNull(form.password),
      webhookBaseUrl: nonEmptyOrNull(form.webhookBaseUrl),
      webhookListen: nonEmptyOrNull(form.webhookListen),
      websocketUrl: nonEmptyOrNull(form.websocketUrl),
      connectionMode: form.platform === 'snowluma' ? (form.connectionMode || 'websocket') : (form.platform === 'feishu' ? 'websocket' : form.connectionMode || 'websocket'),
      mentionPatterns: parseMentions(form.mentionPatternsText),
    };
  }

  function previewSummary(item) {
    const cfg = (item && item.config) || {};
    const parts = [];
    switch (cfg.platform) {
      case 'weixin':
        if (cfg.accountId) parts.push('账号 ' + cfg.accountId);
        if (item.tokenPreview) parts.push('Token ' + item.tokenPreview);
        break;
      case 'feishu':
        if (cfg.domain === 'lark') parts.push('Lark 国际版');
        if (cfg.appId) parts.push('App ' + cfg.appId);
        if (item.appSecretPreview) parts.push('Secret ' + item.appSecretPreview);
        break;
      case 'wecom':
        if (cfg.botId) parts.push('Bot ' + cfg.botId);
        if (item.secretPreview) parts.push('密钥 ' + item.secretPreview);
        break;
      case 'bluebubbles':
        if (cfg.serverUrl) parts.push(cfg.serverUrl);
        if (item.passwordPreview) parts.push('密码 ' + item.passwordPreview);
        break;
      case 'qq':
        parts.push(cfg.domain === 'sandbox' ? '沙箱环境' : '正式环境');
        if (cfg.appId) parts.push('App ' + cfg.appId);
        if (item.appSecretPreview) parts.push('Secret ' + item.appSecretPreview);
        break;
      case 'snowluma': {
        const labels = { websocket: '正向 WS', 'websocket-reverse': '反向 WS', 'http-sse': 'HTTP+SSE', 'http-webhook': 'HTTP+上报' };
        parts.push(labels[cfg.connectionMode] || cfg.connectionMode || '正向 WS');
        if (cfg.connectionMode === 'websocket' || !cfg.connectionMode) {
          if (cfg.websocketUrl) parts.push(cfg.websocketUrl);
          else parts.push('ws://127.0.0.1:3001/');
        } else if (cfg.baseUrl) {
          parts.push(cfg.baseUrl);
        }
        if (item.tokenPreview) parts.push('Token ' + item.tokenPreview);
        break;
      }
      default:
        break;
    }
    return parts.join(' · ') || '尚未配置凭证';
  }

  function normalizeOpenArg(arg) {
    const pick = (value) => {
      const key = String(value || '').toLowerCase();
      if (key === 'about') return 'about';
      if (key === 'snowluma' || key === 'sl' || key === 'snowluma-deploy') return 'snowluma';
      if (key === 'new-session' || key === 'newsession') return 'new-session';
      if (key === 'update' || key === 'updates') return 'updates';
      return 'channels';
    };
    if (typeof arg === 'string') return pick(arg);
    if (arg && typeof arg === 'object') return pick(arg.section);
    return 'channels';
  }

  // -------------------------------------------------------------------------
  // Pure HTML renderers
  // -------------------------------------------------------------------------

  function renderNotice(state) {
    if (!state.notice || !state.notice.text) return '';
    const tone = state.notice.tone || 'info';
    return '<div class="ba-settings-notice" data-tone="' + escapeHtml(tone) + '" role="status" aria-live="polite">'
      + (tone === 'busy' ? starHtml() + ' ' : '')
      + escapeHtml(state.notice.text) + '</div>';
  }

  function renderNav(state) {
    const pendingCount = (state.pairing.pending || []).length;
    const channelsActive = state.section === 'channels';
    const snowlumaActive = state.section === 'snowluma';
    const newSessionActive = state.section === 'new-session';
    const aboutActive = state.section === 'about';
    const updatesActive = state.section === 'updates';
    const navItem = (active, section, icon, label, extra) =>
      '<button type="button" class="ba-settings-nav__item" data-active="' + (active ? 'true' : 'false') + '" data-action="switch-section" data-section="' + section + '">'
      + '<span class="ba-settings-nav__icon" data-fluent-icon="' + icon + '" data-fluent-size="18" aria-hidden="true"></span>'
      + '<span>' + label + '</span>'
      + (extra || '')
      + '</button>';
    const searchQuery = escapeHtml(state.navQuery || '');
    return '<nav class="ba-settings-nav" aria-label="设置分类">'
      + '<label class="ba-settings-nav__search">'
      + '<span class="ba-settings-nav__search-icon" data-fluent-icon="search-20-regular" data-fluent-size="15" aria-hidden="true"></span>'
      + '<input type="search" data-settings-search placeholder="搜索设置" aria-label="搜索设置" value="' + searchQuery + '" autocomplete="off" spellcheck="false">'
      + '</label>'
      + '<p class="ba-settings-nav__group">常用</p>'
      + navItem(newSessionActive, 'new-session', 'add-circle-20-regular', '新对话默认')
      + navItem(channelsActive, 'channels', 'chat-20-regular', '消息渠道',
        '<span class="ba-settings-count" data-nav-pairing-count' + (pendingCount ? '' : ' hidden') + '>' + (pendingCount ? pendingCount : '') + '</span>')
      + '<p class="ba-settings-nav__group">系统</p>'
      + navItem(snowlumaActive, 'snowluma', 'plug-connected-20-regular', 'SnowLuma')
      + navItem(updatesActive, 'updates', 'arrow-clockwise-20-regular', '自动更新',
        '<span class="ba-settings-count" data-nav-update-badge' + (state.updates && state.updates.status && (state.updates.status.runtime.staged_version || state.updates.status.runtime.available_version) ? '' : ' hidden') + '>●</span>')
      + navItem(aboutActive, 'about', 'info-20-regular', '关于')
      + '<p class="ba-settings-nav__empty" data-settings-nav-empty hidden>没有匹配的设置</p>'
      + '</nav>';
  }

  function permissionModeLabel(value) {
    const key = String(value || 'auto');
    const hit = PERMISSION_MODES.find(item => item.value === key);
    return hit ? hit.label.split('·')[0].replace(/（推荐）$/, '').replace(/（默认）$/, '').trim() : key;
  }

  function dmPolicyLabel(value) {
    const key = String(value || 'pairing');
    const hit = DM_POLICIES.find(item => item.value === key);
    return hit ? hit.label.split('·')[0].replace(/（推荐）$/, '').replace(/（默认）$/, '').trim() : key;
  }

  function groupPolicyLabel(value) {
    const key = String(value || 'disabled');
    const hit = GROUP_POLICIES.find(item => item.value === key);
    return hit ? hit.label.split('·')[0].replace(/（推荐）$/, '').replace(/（默认）$/, '').trim() : key;
  }

  function renderBadge(badge) {
    return '<span class="ba-settings-badge" data-tone="' + escapeHtml(badge.tone) + '" data-busy="' + (badge.busy ? 'true' : 'false') + '">'
      + (badge.busy ? starHtml() : '')
      + escapeHtml(badge.label) + '</span>';
  }

  function renderListHtml(state) {
    const items = state.items || [];
    const subTabs = renderSubTabs('list', state);

    let content = '';
    if (state.loading && !items.length) {
      content = '<div class="ba-settings-empty">' + starHtml() + ' <span>正在读取渠道配置…</span></div>';
    } else if (!items.length) {
      content = '<div class="ba-settings-empty-card">'
        + '<div class="ba-settings-empty-card__title">还没有接入渠道</div>'
        + '<p>添加微信、飞书、企业微信、iMessage 或 QQ 后，在聊天里直接给机器人发消息即可使用。</p>'
        + '<button type="button" class="blora-button" data-variant="primary" data-action="open-add">＋ 添加渠道</button>'
        + '</div>';
    } else {
      content = '<div class="ba-settings-channel-list">' + items.map(item => {
        const cfg = item.config || {};
        const meta = PLATFORMS[cfg.platform] || { label: cfg.platform, badge: (cfg.platform || '?').slice(0, 2), tone: '#666' };
        const badge = stateBadge(item.state);
        const title = cfg.name ? (escapeHtml(cfg.name) + ' <span class="ba-settings-muted">(' + escapeHtml(cfg.id) + ')</span>') : escapeHtml(cfg.id);
        const running = item.state === 'online' || item.state === 'starting' || item.state === 'reconnecting';
        const switchLabel = running ? '停止' : '启动';
        return '<section class="ba-settings-channel" data-channel-card="' + escapeHtml(cfg.id) + '">'
          + '<span class="ba-settings-plat-badge" style="background:' + escapeHtml(meta.tone) + '1f;color:' + escapeHtml(meta.tone) + '">' + escapeHtml(meta.badge) + '</span>'
          + '<div class="ba-settings-channel__info">'
          + '<div class="ba-settings-channel__title"><strong>' + title + '</strong>'
          + '<span class="ba-settings-state-cell" data-state-cell="' + escapeHtml(cfg.id) + '">' + renderBadge(badge) + '</span></div>'
          + '<div class="ba-settings-muted">' + escapeHtml(meta.label) + ' · ' + escapeHtml(previewSummary(item)) + '</div>'
          + '<div class="ba-settings-error-text" data-error-cell="' + escapeHtml(cfg.id) + '"' + (item.lastError ? '' : ' hidden') + '>' + (item.lastError ? escapeHtml(item.lastError) : '') + '</div>'
          + (cfg.platform === 'qq' || ((item.platformPermissions || []).length > 0)
            ? '<div class="ba-settings-permission-summary" data-permission-cell="' + escapeHtml(cfg.id) + '">'
              + cardPermissionSummaryHtml(item, Boolean(state.expandedPermissions && state.expandedPermissions[cfg.id]))
              + '</div>'
              + (state.expandedPermissions && state.expandedPermissions[cfg.id] && (item.platformPermissions || []).length > 0
                ? '<div class="ba-settings-permissions-panel" data-permissions-panel="' + escapeHtml(cfg.id) + '">'
                  + cardPermissionPanelHtml(item) + '</div>'
                : '')
            : '')
          + '</div>'
          + '<div class="ba-settings-channel__actions">'
          + '<button type="button" class="blora-button ba-settings-icon-btn" data-variant="ghost" data-size="icon" data-action="edit-channel" data-id="' + escapeHtml(cfg.id) + '" title="编辑" aria-label="编辑"><span data-fluent-icon="edit-20-regular" data-fluent-size="18" aria-hidden="true"></span></button>'
          + '<button type="button" role="switch" aria-checked="' + (running ? 'true' : 'false') + '" aria-label="' + escapeHtml(switchLabel) + '" title="' + escapeHtml(switchLabel) + '" class="ba-settings-switch" data-active="' + (running ? 'true' : 'false') + '" data-action="toggle-channel" data-id="' + escapeHtml(cfg.id) + '" data-start="' + (running ? '0' : '1') + '"><span class="ba-settings-switch__knob"></span></button>'
          + '</div>'
          + '</section>';
      }).join('') + '</div>';
    }

    return '<div class="ba-settings-toolbar">'
      + '<h3 class="ba-settings-heading">消息渠道</h3>'
      + '<div class="ba-settings-actions">'
      + '<button type="button" class="blora-button ba-settings-icon-btn" data-variant="ghost" data-size="icon" data-action="refresh" title="刷新" aria-label="刷新">' + (state.loading ? starHtml() : '<span data-fluent-icon="arrow-clockwise-20-regular" data-fluent-size="18" aria-hidden="true"></span>') + '</button>'
      + '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="open-add">＋ 添加渠道</button>'
      + '</div></div>'
      + renderNotice(state)
      + subTabs
      + content;
  }

  function renderAddPickerHtml() {
    const cards = [
      {
        platform: 'weixin',
        buttons: [
          '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="start-qr" data-kind="weixin">扫码登录（推荐）</button>',
          '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="pick-manual" data-platform="weixin">手动填写</button>',
        ],
      },
      {
        platform: 'feishu',
        buttons: [
          '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="start-qr" data-kind="feishu">扫码建应用</button>',
          '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="pick-manual" data-platform="feishu">手填 App ID</button>',
        ],
      },
      {
        platform: 'wecom',
        buttons: [
          '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="pick-manual" data-platform="wecom">填写凭证添加</button>',
        ],
      },
      {
        platform: 'bluebubbles',
        buttons: [
          '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="pick-manual" data-platform="bluebubbles">连接 BlueBubbles</button>',
        ],
      },
      {
        platform: 'qq',
        buttons: [
          '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="pick-manual" data-platform="qq">填写 AppID 添加</button>',
        ],
      },
      {
        platform: 'snowluma',
        buttons: [
          '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="snowluma-wizard">部署向导（推荐）</button>',
          '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="pick-manual" data-platform="snowluma">手动填写 OneBot</button>',
        ],
      },
    ];
    return '<div class="ba-settings-toolbar">'
      + '<h3 class="ba-settings-heading">选择平台</h3>'
      + '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="back-list">返回</button>'
      + '</div>'
      + '<div class="ba-settings-add-grid">'
      + cards.map(c => {
        const m = PLATFORMS[c.platform];
        return '<div class="ba-settings-add-card">'
          + '<span class="ba-settings-plat-badge ba-settings-plat-badge--lg" style="background:' + m.tone + '1f;color:' + m.tone + '">' + escapeHtml(m.badge) + '</span>'
          + '<h4>' + escapeHtml(m.label) + '</h4>'
          + '<p>' + escapeHtml(m.desc) + '</p>'
          + '<div class="ba-settings-actions">' + c.buttons.join('') + '</div>'
          + '</div>';
      }).join('')
      + '</div>';
  }

  function optionsHtml(list, selected) {
    return list.map(o => '<option value="' + escapeHtml(o.value) + '"' + (o.value === selected ? ' selected' : '') + '>' + escapeHtml(o.label) + '</option>').join('');
  }

  function fieldText(label, field, value, opts) {
    const o = opts || {};
    const type = o.type || 'text';
    const placeholder = o.placeholder || '';
    const valueAttr = type === 'password' ? '' : (' value="' + escapeHtml(value || '') + '"');
    return '<label class="ba-settings-field">'
      + '<span class="ba-settings-label">' + escapeHtml(label) + '</span>'
      + '<div class="ba-settings-input-row">'
      + '<input class="blora-input" type="' + type + '" data-field="' + escapeHtml(field) + '"'
      + valueAttr
      + ' placeholder="' + escapeHtml(placeholder) + '"'
      + (o.readonly ? ' readonly' : '')
      + (o.autocomplete !== false ? ' autocomplete="' + (type === 'password' ? 'new-password' : 'off') + '"' : '')
      + ' spellcheck="false">'
      + (type === 'password' ? '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="toggle-secret" data-secret-field="' + escapeHtml(field) + '">显示</button>' : '')
      + '</div>'
      + (o.hint ? '<span class="ba-settings-hint">' + escapeHtml(o.hint) + '</span>' : '')
      + '</label>';
  }

  function renderSecretField(label, field, formValue, preview, hint) {
    const hasPreview = Boolean(preview);
    return fieldText(label, field, formValue, {
      type: 'password',
      placeholder: hasPreview ? ('已配置（' + preview + '），留空保持不变') : '输入后保存',
      hint: hint || (hasPreview ? '已保存的密钥不回显；填入新值才会覆盖。' : '密钥将以 0600 权限保存在本机。'),
    });
  }

  function groupPolicyHint(platform) {
    if (platform === 'weixin') return '个人微信以 1v1 私聊为主。';
    if (platform === 'feishu') return '群内默认需 @机器人。';
    if (platform === 'bluebubbles') return 'iMessage 群推荐 mention 或 allowlist 策略。';
    if (platform === 'qq') return 'QQ 群只推送 @机器人的消息，推荐 mention。';
    if (platform === 'snowluma') return '群内 @机器人 或引用回复即可对话。';
    return '';
  }

  function renderFormHtml(state) {
    const f = state.form;
    const meta = PLATFORMS[f.platform] || { label: f.platform };
    const preview = (state.formPreviews && state.formPreviews[f.platform]) || '';
    let credFields = '';
    switch (f.platform) {
      case 'weixin':
        credFields = '<div class="ba-settings-inline-banner">'
          + '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="start-qr" data-kind="weixin"' + (state.formIsEdit ? ' data-channel-id="' + escapeHtml(f.id) + '"' : '') + '>扫码自动获取</button>'
          + '</div>'
          + '<div class="ba-settings-form-grid">'
          + fieldText('Bot Account ID', 'accountId', f.accountId, { placeholder: '扫码后自动填入' })
          + renderSecretField('Bot Token', 'token', f.token, preview || (state.formIsEdit ? '' : ''), '')
          + '</div>'
          + '<details class="ba-settings-advanced"><summary>高级选项</summary>'
          + '<div class="ba-settings-form-grid" style="margin-top:10px">'
          + fieldText('iLink API 地址', 'baseUrl', f.baseUrl, { placeholder: '默认 https://ilinkai.weixin.qq.com' })
          + '</div></details>';
        break;
      case 'feishu':
        credFields = '<div class="ba-settings-inline-banner">'
          + '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="start-qr" data-kind="feishu"' + (state.formIsEdit ? ' data-channel-id="' + escapeHtml(f.id) + '"' : '') + '>扫码创建应用</button>'
          + '</div>'
          + '<div class="ba-settings-form-grid">'
          + fieldText('App ID', 'appId', f.appId, { placeholder: 'cli_xxxxxxxx' })
          + renderSecretField('App Secret', 'appSecret', f.appSecret, preview, '')
          + '<label class="ba-settings-field"><span class="ba-settings-label">域名</span>'
          + '<select class="blora-input" data-field="domain">'
          + '<option value="feishu"' + (f.domain !== 'lark' ? ' selected' : '') + '>飞书（中国版）</option>'
          + '<option value="lark"' + (f.domain === 'lark' ? ' selected' : '') + '>Lark（国际版）</option>'
          + '</select></label>'
          + '</div>';
        break;
      case 'wecom':
        credFields = '<div class="ba-settings-form-grid">'
          + fieldText('Bot ID', 'botId', f.botId, { placeholder: '企业微信 AI Bot 的 botId' })
          + renderSecretField('Secret', 'secret', f.secret, preview, '')
          + '</div>';
        break;
      case 'qq':
        credFields = '<div class="ba-settings-form-grid">'
          + fieldText('App ID *', 'appId', f.appId, { placeholder: 'QQ 开放平台 AppID' })
          + renderSecretField('App Secret *', 'appSecret', f.appSecret, preview, '')
          + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-field="qqSandbox"' + (f.qqSandbox ? ' checked' : '') + '><span>使用 QQ 沙箱环境调试</span></label>'
          + '</div>';
        break;
      case 'snowluma':
        credFields = '<div class="ba-settings-inline-banner">'
          + '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="snowluma-wizard">部署向导</button>'
          + '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="switch-section" data-section="snowluma">管理实例</button></div>'
          + '<div class="ba-settings-form-grid">'
          + '<label class="ba-settings-field"><span class="ba-settings-label">连接模式 *</span><select class="blora-input" data-field="connectionMode">'
          + optionsHtml([
              { value: 'websocket', label: 'websocket · 正向 WebSocket' },
              { value: 'websocket-reverse', label: 'websocket-reverse · 反向 WebSocket' },
              { value: 'http-sse', label: 'http-sse · HTTP + SSE' },
              { value: 'http-webhook', label: 'http-webhook · HTTP + 事件上报' },
            ], f.connectionMode || 'websocket') + '</select></label>'
          + renderSecretField('OneBot accessToken *', 'token', f.token, preview, '')
          + '</div>'
          + '<details class="ba-settings-advanced"><summary>高级选项</summary>'
          + '<div class="ba-settings-form-grid" style="margin-top:10px">'
          + fieldText('WebSocket 服务地址', 'websocketUrl', f.websocketUrl, { placeholder: 'ws://127.0.0.1:3001/' })
          + fieldText('HTTP 服务地址', 'baseUrl', f.baseUrl, { placeholder: 'http://127.0.0.1:3000' })
          + fieldText('回调基础地址 webhookBaseUrl', 'webhookBaseUrl', f.webhookBaseUrl, { placeholder: '默认同 daemon 地址' })
          + fieldText('独立回调监听 webhookListen', 'webhookListen', f.webhookListen, { placeholder: '如 0.0.0.0:8765' })
          + '</div></details>';
        break;
      case 'bluebubbles':
        credFields = '<div class="ba-settings-form-grid">'
          + fieldText('服务地址', 'serverUrl', f.serverUrl, { placeholder: 'http://127.0.0.1:1234' })
          + renderSecretField('密码', 'password', f.password, preview, '')
          + '</div>'
          + '<details class="ba-settings-advanced"><summary>高级选项</summary>'
          + '<div class="ba-settings-form-grid" style="margin-top:10px">'
          + fieldText('回调基础地址 webhookBaseUrl', 'webhookBaseUrl', f.webhookBaseUrl, { placeholder: '默认同 daemon 地址' })
          + fieldText('独立回调监听 webhookListen', 'webhookListen', f.webhookListen, { placeholder: '如 0.0.0.0:8765' })
          + fieldText('群聊提及关键词', 'mentionPatternsText', f.mentionPatternsText, { placeholder: '默认 blora' })
          + '</div></details>';
        break;
      default:
        credFields = '';
    }

    let qqPermissionsSection = '';
    if (f.platform === 'qq') {
      const item = (state.items || []).find(i => i.config && i.config.id === f.id);
      const perms = (item && item.platformPermissions) || [];
      qqPermissionsSection = '<section class="ba-settings-card ba-settings-form-section" data-qq-permissions>'
        + '<div class="ba-connect-card__head"><strong>QQ 平台权限</strong></div>'
        + renderPermissionList(perms)
        + '</section>';
    }

    return '<div class="ba-settings-toolbar">'
      + '<h3 class="ba-settings-heading">' + (state.formIsEdit ? '编辑渠道' : '添加' + escapeHtml(meta.label)) + '</h3>'
      + '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="back-list">返回</button></div>'
      + renderNotice(state)
      + '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>基础信息</strong></div>'
      + '<div class="ba-settings-form-grid">'
      + fieldText('渠道 ID *', 'id', f.id, { readonly: state.formIsEdit, placeholder: 'feishu-main' })
      + fieldText('显示名称', 'name', f.name, { placeholder: '可选' })
      + '</div>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-field="enabled"' + (f.enabled ? ' checked' : '') + '><span>启用该渠道（保存后自动启动）</span></label>'
      + '</section>'
      + '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>接入凭证</strong></div>'
      + credFields
      + '</section>'
      + qqPermissionsSection
      + '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>访问控制</strong></div>'
      + '<div class="ba-settings-form-grid">'
      + '<label class="ba-settings-field"><span class="ba-settings-label">工具审批</span><select class="blora-input" data-field="permissionMode">'
      + optionsHtml(PERMISSION_MODES, f.permissionMode) + '</select></label>'
      + '<label class="ba-settings-field"><span class="ba-settings-label">私聊策略</span><select class="blora-input" data-field="dmPolicy">'
      + optionsHtml(DM_POLICIES, f.dmPolicy) + '</select></label>'
      + '<label class="ba-settings-field"><span class="ba-settings-label">群聊策略</span><select class="blora-input" data-field="groupPolicy">'
      + optionsHtml(GROUP_POLICIES, f.groupPolicy) + '</select>'
      + '<span class="ba-settings-hint">' + escapeHtml(groupPolicyHint(f.platform)) + '</span></label>'
      + '</div>'
      + '<details class="ba-settings-advanced"' + (state.highlightAllowAll ? ' open' : '') + '><summary>高级选项（白名单、工作区等）</summary>'
      + '<div class="ba-settings-form-grid" style="margin-top:10px">'
      + fieldText('绑定工作区路径', 'workspace', f.workspace, { placeholder: '留空使用默认工作区' })
      + fieldText('白名单用户 ID（逗号或空格分隔）', 'allowedUsersText', f.allowedUsersText, { placeholder: '留空不限制' })
      + '<label class="ba-settings-field ba-settings-check' + (state.highlightAllowAll ? ' ba-settings-attention' : '') + '"><input type="checkbox" data-field="allowAllUsers"' + (f.allowAllUsers ? ' checked' : '') + '><span>允许所有用户（开放策略必需，慎用）</span></label>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-field="requireMention"' + (f.requireMention ? ' checked' : '') + '><span>群聊需要 @ 机器人或关键词才响应</span></label>'
      + fieldText('允许的群 ID（逗号分隔，留空不限群）', 'groupAllowedIdsText', f.groupAllowedIdsText, {
        hint: f.platform === 'bluebubbles' ? 'iMessage 群 GUID 完整填写（含 ;+;）。' : (f.platform === 'qq' ? 'QQ 群白名单填写 group_openid。' : ''),
      })
      + (f.platform === 'weixin' ? '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-field="splitMultiline"' + (f.splitMultiline ? ' checked' : '') + '><span>多行文本按行拆成多条气泡</span></label>' : '')
      + '</div></details>'
      + '</section>'
      + '<div class="ba-settings-sticky-bar">'
      + (state.formIsEdit
        ? '<button type="button" class="blora-button ba-settings-danger-btn" data-variant="ghost" data-action="delete-channel" data-id="' + escapeHtml(f.id) + '">删除渠道</button>'
          + '<button type="button" class="blora-button" data-variant="ghost" data-action="restart-channel" data-id="' + escapeHtml(f.id) + '">重启渠道</button>'
        : '')
      + '<span class="ba-settings-sticky-bar__spacer"></span>'
      + '<button type="button" class="blora-button" data-variant="outline" data-action="back-list">取消</button>'
      + '<button type="button" class="blora-button" data-variant="primary" data-action="save-form"' + (state.busy ? ' disabled' : '') + '>'
      + (state.busy ? starHtml() + ' ' + escapeHtml(state.busy) : (state.formIsEdit ? '保存并应用' : '创建并启用')) + '</button>'
      + '</div>';
  }

  function renderQrHtml(state) {
    const qr = state.qr || {};
    const isWx = qr.kind === 'weixin';
    const title = isWx ? '微信扫码登录' : '飞书扫码创建应用';
    const done = qr.status === 'confirmed';
    const failed = qr.status === 'failed' || qr.status === 'expired';
    let statusLabel = '等待扫码…';
    let badgeTone = 'busy';
    if (qr.status === 'scanned') statusLabel = isWx ? '已扫码，请在手机上点击确认…' : '已扫码，正在授权…';
    else if (done) { statusLabel = '✅ 已完成，渠道已保存并启动'; badgeTone = 'ok'; }
    else if (failed) { statusLabel = qr.message || (qr.status === 'expired' ? '二维码已过期，请重新生成' : '扫码失败'); badgeTone = 'danger'; }
    const svg = cleanSvg(qr.qrSvg);
    const now = Date.now();
    const deadline = qr.deadlineMs || (now + 300000);
    const remainSec = Math.max(0, Math.round((deadline - now) / 1000));
    const percent = Math.max(0, Math.min(100, Math.round(((deadline - now) / 300000) * 100)));
    const hint = isWx ? '用微信扫一扫，并在手机上确认。' : '用飞书或 Lark 扫一扫并确认授权。';
    return '<div class="ba-settings-toolbar">'
      + '<div><h3 class="ba-settings-heading">' + escapeHtml(title) + '</h3><p class="ba-settings-muted">' + escapeHtml(hint) + '</p></div>'
      + '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="back-list">返回列表</button>'
      + '</div>'
      + '<div class="ba-settings-qr-layout">'
      + '<div class="ba-settings-qr-col">'
      + '<div class="ba-settings-qr-box">'
      + (svg && !done ? svg : '<div class="ba-settings-qr-placeholder">' + (done ? '✅' : starHtml()) + '</div>')
      + '</div>'
      + (!done && !failed
        ? '<div class="ba-settings-qr-timer" data-qr-timer>有效期约剩 ' + remainSec + ' 秒</div>'
          + '<div class="ba-settings-qr-bar"><div class="ba-settings-qr-bar__fill" data-qr-bar style="width:' + percent + '%"></div></div>'
        : '')
      + '</div>'
      + '<div class="ba-settings-qr-info">'
      + renderBadge({ label: statusLabel, tone: badgeTone, busy: !done && !failed && qr.status !== 'scanned' })
      + (qr.message && !failed ? '<p class="ba-settings-muted">' + escapeHtml(qr.message) + '</p>' : '')
      + (done
        ? '<p>渠道 ID：<code>' + escapeHtml(qr.resultChannelId || qr.targetChannelId || '已自动创建') + '</code></p>'
          + '<button type="button" class="blora-button" data-variant="primary" data-action="back-list">返回渠道列表</button>'
        : '')
      + (!done && qr.qrUrl
        ? '<div class="ba-settings-qr-link"><code>' + escapeHtml(qr.qrUrl) + '</code></div>'
          + '<div class="ba-settings-actions">'
          + '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="copy-qr-url">复制扫码链接</button>'
          + (failed ? '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="retry-qr">重新生成二维码</button>' : '')
          + '</div>'
        : (!done && !failed ? '<p>' + starHtml() + ' 正在准备二维码…</p>' : ''))
      + '</div></div>';
  }

  function formatTime(ms) {
    const n = Number(ms || 0);
    if (!n) return '';
    try { return new Date(n).toLocaleString(); } catch (_) { return ''; }
  }

  function renderSubTabs(active, state) {
    const userPending = ((state.pairing && state.pairing.pending) || []).length;
    const gPending = ((state.groups && state.groups.pending) || []).length;
    return '<div class="ba-settings-subtabs" role="tablist">'
      + '<button type="button" class="ba-settings-subtab" data-active="' + (active === 'list' ? 'true' : 'false') + '" data-action="switch-sub" data-sub="list">渠道列表</button>'
      + '<button type="button" class="ba-settings-subtab" data-active="' + (active === 'pairing' ? 'true' : 'false') + '" data-action="switch-sub" data-sub="pairing">私聊授权'
      + (userPending ? ' <span class="ba-settings-pill">' + userPending + '</span>' : '')
      + '</button>'
      + '<button type="button" class="ba-settings-subtab" data-active="' + (active === 'groups' ? 'true' : 'false') + '" data-action="switch-sub" data-sub="groups">群聊授权'
      + (gPending ? ' <span class="ba-settings-pill">' + gPending + '</span>' : '')
      + '</button></div>';
  }

  function renderGroupAuthHtml(state) {
    const g = state.groups || { pending: [], approved: [] };
    const pending = g.pending || [];
    const approved = g.approved || [];
    const channelOptions = (state.items || []).map(item => {
      const id = item.config && item.config.id;
      return id ? '<option value="' + escapeHtml(id) + '">' + escapeHtml(id) + '</option>' : '';
    }).join('');

    const rowHtml = (item, isPending) => {
      const scopeLabel = item.memberScope === 'all' ? '所有人可用' : '仅私聊已授权成员可用';
      const scopeSelect = isPending
        ? '<select class="blora-input" data-group-approve-scope="' + escapeHtml(item.channelId + '|' + item.groupId) + '">'
          + '<option value="authorized" selected>仅私聊已授权成员可用（默认，更安全）</option>'
          + '<option value="all">所有人可用</option></select>'
        : '<select class="blora-input" data-group-scope-select data-channel-id="' + escapeHtml(item.channelId) + '" data-group-id="' + escapeHtml(item.groupId) + '">'
          + '<option value="authorized"' + (item.memberScope !== 'all' ? ' selected' : '') + '>仅私聊已授权成员可用</option>'
          + '<option value="all"' + (item.memberScope === 'all' ? ' selected' : '') + '>所有人可用</option></select>';
      const reqLabel = item.requesterId
        ? escapeHtml(item.requesterName || item.requesterId)
        : '管理员手动添加';
      const timeLine = isPending
        ? '申请于 ' + escapeHtml(formatTime(item.createdAtMs))
        : ('批准于 ' + escapeHtml(formatTime(item.approvedAtMs || item.createdAtMs)));
      return '<div class="ba-settings-pair-row" data-group-row="' + escapeHtml(item.channelId + '|' + item.groupId) + '">'
        + '<div><strong>群 <code>' + escapeHtml(item.groupId) + '</code></strong> '
        + '<span class="ba-settings-badge" data-tone="' + (isPending ? 'busy' : 'ok') + '">' + (isPending ? '待批准' : scopeLabel) + '</span>'
        + '<div class="ba-settings-muted">渠道 <code>' + escapeHtml(item.channelId) + '</code> · 申请人：' + reqLabel + ' · ' + timeLine + '</div>'
        + '<div class="ba-settings-muted">工具审批（/approve、/deny）始终仅限私聊已授权用户执行。</div></div>'
        + '<div class="ba-settings-actions">'
        + (isPending
          ? scopeSelect + '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="group-approve" data-channel-id="' + escapeHtml(item.channelId) + '" data-group-id="' + escapeHtml(item.groupId) + '">批准本群</button>'
          : scopeSelect + '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="group-scope-save" data-channel-id="' + escapeHtml(item.channelId) + '" data-group-id="' + escapeHtml(item.groupId) + '">保存范围</button>')
        + '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="group-revoke" data-channel-id="' + escapeHtml(item.channelId) + '" data-group-id="' + escapeHtml(item.groupId) + '">撤销/移除</button>'
        + '</div></div>';
    };

    return '<div class="ba-settings-toolbar">'
      + '<h3 class="ba-settings-heading">群聊授权</h3>'
      + '<button type="button" class="blora-button ba-settings-icon-btn" data-variant="ghost" data-size="icon" data-action="refresh" title="刷新" aria-label="刷新"><span data-fluent-icon="arrow-clockwise-20-regular" data-fluent-size="18" aria-hidden="true"></span></button></div>'
      + renderNotice(state)
      + renderSubTabs('groups', state)
      + '<details class="ba-settings-advanced"><summary>手动添加群</summary>'
      + '<p class="ba-settings-hint">群内发送 <code>/group</code> 获取群 ID；QQ 填写 <code>group_openid</code>，不是 QQ 群号。</p>'
      + '<div class="ba-settings-code-bar">'
      + '<select class="blora-input" data-group-add-channel>' + channelOptions + '</select>'
      + '<input class="blora-input" data-group-add-id placeholder="输入群 ID（group_openid 等）" autocomplete="off" spellcheck="false">'
      + '<select class="blora-input" data-group-add-scope><option value="authorized" selected>仅私聊已授权成员</option><option value="all">所有人可用</option></select>'
      + '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="group-add-manual">添加并批准</button>'
      + '</div></details>'
      + '<section class="ba-settings-card ba-settings-form-section"><div class="ba-connect-card__head"><strong>待批准群申请 (' + pending.length + ')</strong></div>'
      + (pending.length ? pending.map(i => rowHtml(i, true)).join('') : '<p class="ba-settings-muted">当前没有待批准的群申请</p>') + '</section>'
      + '<section class="ba-settings-card ba-settings-form-section"><div class="ba-connect-card__head"><strong>已授权群 (' + approved.length + ')</strong></div>'
      + (approved.length ? approved.map(i => rowHtml(i, false)).join('') : '<p class="ba-settings-muted">暂无已授权群</p>') + '</section>';
  }

  function renderPairingHtml(state) {
    const subTabs = renderSubTabs('pairing', state);

    const filter = state.pairingFilter || '';
    const pendingList = filter
      ? (state.pairing.pending || []).filter(p => p.channelId === filter)
      : (state.pairing.pending || []);
    const approvedList = filter
      ? (state.pairing.approved || []).filter(p => p.channelId === filter)
      : (state.pairing.approved || []);

    const pendingRows = pendingList.length
      ? pendingList.map(p => {
        const meta = PLATFORMS[p.platform] || { label: p.platform };
        return '<div class="ba-settings-pair-row">'
          + '<div><strong>' + escapeHtml(p.userName || p.userId) + '</strong>'
          + '<div class="ba-settings-muted">用户 ID：<code>' + escapeHtml(p.userId) + '</code> · 渠道 <code>' + escapeHtml(p.channelId) + '</code>（' + escapeHtml(meta.label) + '）</div>'
          + '<div class="ba-settings-muted">有效期至 ' + escapeHtml(formatTime(p.expiresAtMs)) + '</div></div>'
          + '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="pairing-approve" data-channel-id="' + escapeHtml(p.channelId) + '" data-user-id="' + escapeHtml(p.userId) + '">批准该用户</button>'
          + '</div>';
      }).join('')
      : '<p class="ba-settings-muted">暂无待批准请求</p>';

    const approvedRows = approvedList.length
      ? approvedList.map(p => {
        const meta = PLATFORMS[p.platform] || { label: p.platform };
        return '<div class="ba-settings-pair-row">'
          + '<div><strong>' + escapeHtml(p.userName || p.userId) + '</strong>'
          + '<div class="ba-settings-muted"><code>' + escapeHtml(p.userId) + '</code> · ' + escapeHtml(p.channelId) + '（' + escapeHtml(meta.label) + '）· ' + escapeHtml(formatTime(p.approvedAtMs)) + '</div></div>'
          + '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-action="pairing-revoke" data-channel-id="' + escapeHtml(p.channelId) + '" data-user-id="' + escapeHtml(p.userId) + '">撤销授权</button>'
          + '</div>';
      }).join('')
      : '<p class="ba-settings-muted">暂无已授权用户</p>';

    const channelOptions = (state.items || []).map(item => {
      const id = item.config && item.config.id;
      return id ? '<option value="' + escapeHtml(id) + '">' + escapeHtml(id) + '</option>' : '';
    }).join('');

    return '<div class="ba-settings-toolbar">'
      + '<h3 class="ba-settings-heading">私聊授权</h3>'
      + '<button type="button" class="blora-button ba-settings-icon-btn" data-variant="ghost" data-size="icon" data-action="refresh" title="刷新" aria-label="刷新"><span data-fluent-icon="arrow-clockwise-20-regular" data-fluent-size="18" aria-hidden="true"></span></button>'
      + '</div>'
      + renderNotice(state)
      + subTabs
      + (filter ? '<div class="ba-settings-inline-banner">仅显示渠道「' + escapeHtml(filter) + '」的配对记录 <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-action="clear-pairing-filter">显示全部</button></div>' : '')
      + '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>输入配对码</strong></div>'
      + '<div class="ba-settings-code-bar">'
      + '<select class="blora-input" data-pairing-code-channel>' + channelOptions + '</select>'
      + '<input class="blora-input" data-pairing-code-input placeholder="输入 8 位配对码（如 K7M2P9QX）" maxlength="16" autocomplete="off" spellcheck="false">'
      + '<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-action="approve-by-code">批准</button>'
      + '</div></section>'
      + '<div class="ba-settings-pair-grid">'
      + '<section class="ba-settings-card ba-settings-form-section"><div class="ba-connect-card__head"><strong>待批准请求 (' + pendingList.length + ')</strong></div>' + pendingRows + '</section>'
      + '<section class="ba-settings-card ba-settings-form-section"><div class="ba-connect-card__head"><strong>已授权用户 (' + approvedList.length + ')</strong></div>' + approvedRows + '</section>'
      + '</div>';
  }


  function renderUpdatesHtml(state) {
    const u = (state && state.updates) || { status: null, busy: '', error: null, notice: null, confirmAction: null };
    const st = u.status || null;
    const cfg = (st && st.config) || { mode: 'staged', channel: 'stable', check_interval_hours: 6 };
    const rt = (st && st.runtime) || {};
    const im = (st && st.install_method) || { label: '未知', kind: 'development', can_auto_apply: false };
    const isBusy = Boolean(u.busy);
    const channelLabel = cfg.channel === 'beta' ? '测试版（beta）' : '稳定版（stable）';
    let headline = '';
    let tone = 'info';
    if (u.error) {
      headline = '更新状态异常：' + u.error;
      tone = 'danger';
    } else if (rt.staged_version) {
      headline = '新版本 ' + rt.staged_version + ' 已下载校验完成，空闲时生效';
      tone = 'success';
    } else if (rt.available_version) {
      headline = '发现新版本 ' + rt.available_version + '（当前 ' + ((st && st.current_version) || '') + '）';
      tone = 'info';
    } else if (st) {
      headline = '当前已是最新版本 ' + st.current_version;
      tone = 'success';
    } else {
      headline = isBusy ? '正在读取版本与更新状态…' : '尚未读取更新状态';
    }
    const format = ts => {
      if (!ts) return '尚未检查';
      try { return new Date(Number(ts) * 1000).toLocaleString(); } catch (_) { return String(ts); }
    };
    const confirmHint = action => u.confirmAction === action ? '再次点击确认执行' : '';
    const safeUrl = /^https:\/\/github\.com\//.test(rt.release_url || '') ? rt.release_url : '';

    const modeCards = [
      { value: 'staged', title: '自动更新', desc: '后台下载，空闲时切换' },
      { value: 'notify', title: '仅提示', desc: '发现新版本时提醒' },
      { value: 'off', title: '关闭自动更新', desc: '只手动检查' },
    ].map(o =>
      '<button type="button" class="ba-settings-choice" data-active="' + (cfg.mode === o.value ? 'true' : 'false') + '" data-update-field="mode" data-value="' + o.value + '"' + (isBusy ? ' disabled' : '') + ' data-action="update-option" data-field="mode">'
      + '<strong>' + o.title + '</strong><span>' + o.desc + '</span></button>'
    ).join('');

    return '<div class="ba-settings-section" data-updates-section>'
      + '<div class="ba-settings-toolbar"><h3 class="ba-settings-heading">自动更新</h3>'
      + '<button type="button" class="blora-button ba-settings-icon-btn" data-variant="ghost" data-size="icon" data-action="update-refresh" title="刷新状态" aria-label="刷新状态"' + (isBusy ? ' disabled' : '') + '><span data-fluent-icon="arrow-clockwise-20-regular" data-fluent-size="18" aria-hidden="true"></span></button></div>'
      + (u.notice ? '<div class="ba-settings-notice" data-tone="success" role="status">' + escapeHtml(u.notice) + '</div>' : '')
      + (u.error ? '<div class="ba-settings-notice" data-tone="danger" role="alert">' + escapeHtml(u.error) + '</div>' : '')
      + '<section class="ba-settings-card ba-settings-update-hero" data-update-headline data-tone="' + tone + '">'
      + '<div class="ba-settings-update-hero__main">'
      + '<span class="ba-settings-update-version">' + escapeHtml((st && st.current_version) || '—') + '</span>'
      + '<strong>' + (isBusy ? starHtml() + ' ' : '') + escapeHtml(headline) + '</strong>'
      + '</div>'
      + '<div class="ba-settings-muted">' + escapeHtml(im.label || im.kind || '—') + ' · 上次检查 ' + escapeHtml(format(rt.last_checked_at))
      + (safeUrl ? ' · <a href="' + escapeHtml(safeUrl) + '" target="_blank" rel="noopener noreferrer">Release</a>' : '') + '</div>'
      + (st && st.supports_apply === false ? '<p class="ba-settings-hint">当前安装方式不支持原地自动切换，请使用对应安装包或包管理器升级。</p>' : '')
      + '</section>'
      + '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>更新方式</strong></div>'
      + '<div class="ba-settings-choices">' + modeCards + '</div>'
      + '<div class="ba-settings-actions" style="justify-content:space-between;flex-wrap:wrap;gap:12px">'
      + '<select class="ba-settings-visually-hidden" data-update-field="channel" aria-hidden="true" tabindex="-1"><option value="stable"' + (cfg.channel !== 'beta' ? ' selected' : '') + '>稳定版</option><option value="beta"' + (cfg.channel === 'beta' ? ' selected' : '') + '>测试版</option></select>'
      + '<div class="ba-settings-segmented" role="radiogroup" aria-label="发布频道">'
      + '<button type="button" class="ba-settings-segment" data-active="' + (cfg.channel !== 'beta' ? 'true' : 'false') + '" data-update-field="channel" data-action="update-option" data-field="channel" data-value="stable"' + (isBusy ? ' disabled' : '') + '>稳定版</button>'
      + '<button type="button" class="ba-settings-segment" data-active="' + (cfg.channel === 'beta' ? 'true' : 'false') + '" data-update-field="channel" data-action="update-option" data-field="channel" data-value="beta"' + (isBusy ? ' disabled' : '') + '>测试版</button>'
      + '</div>'
      + '<span class="ba-settings-muted">检查间隔 <strong>' + escapeHtml(String(cfg.check_interval_hours || 6)) + ' 小时</strong></span>'
      + '</div>'
      + '</section>'
      + '<div class="ba-settings-actions">'
      + '<button type="button" class="blora-button" data-variant="outline" data-action="update-check"' + (isBusy ? ' disabled' : '') + '>' + (u.busy === 'check' ? starHtml() + ' ' : '') + '检查更新</button>'
      + '<button type="button" class="blora-button" data-variant="primary" data-action="update-apply"' + (isBusy || (st && st.supports_apply === false) ? ' disabled' : '') + '>' + (u.busy === 'apply' ? starHtml() + ' ' : '') + (confirmHint('apply') || '立即更新并重启') + '</button>'
      + '<button type="button" class="blora-button ba-settings-danger-btn" data-variant="ghost" data-action="update-rollback"' + (isBusy ? ' disabled' : '') + '>' + (u.busy === 'rollback' ? starHtml() + ' ' : '') + (confirmHint('rollback') || '回滚上一版本') + '</button>'
      + '</div></div>';
  }

  function renderAboutHtml(state) {
    const items = state.items || [];
    const online = items.filter(i => i.state === 'online').length;
    return '<div class="ba-settings-toolbar"><h3 class="ba-settings-heading">关于</h3></div>'
      + '<div class="ba-settings-stat-row">'
      + '<div class="ba-settings-stat"><strong>' + items.length + '</strong><span>已配置渠道</span></div>'
      + '<div class="ba-settings-stat"><strong>' + online + '</strong><span>在线</span></div>'
      + '<div class="ba-settings-stat"><strong>0600</strong><span>密钥文件权限</span></div>'
      + '</div>'
      + '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-detail__grid">'
      + '<span>配置目录</span><span><code>~/.blora/channels/</code></span>'
      + '<span>默认审批</span><span>在聊天内回复 <code>/approve</code> 或 <code>/deny</code></span>'
      + '<span>完整文档</span><span><code>docs/operations/channels.md</code></span>'
      + '</div></section>';
  }

  const NEW_SESSION_MODE_OPTIONS = [
    { value: '', label: '跟随默认（Code）' },
    { value: 'code', label: 'Code' },
    { value: 'work', label: 'Work' },
    { value: 'agent', label: 'Agent' },
    { value: 'imagine', label: 'Imagine' },
    { value: 'group', label: 'Group' },
  ];
  const NEW_SESSION_PERMISSION_OPTIONS = [
    { value: '', label: '跟随默认（自动模式）' },
    { value: 'auto', label: '自动模式' },
    { value: 'acceptEdits', label: '允许编辑' },
    { value: 'default', label: '默认确认' },
    { value: 'plan', label: '计划（只读）' },
    { value: 'bypassPermissions', label: '全自动' },
  ];

  function newSessionModelOptions(newSession) {
    const ns = newSession || {};
    const opts = [{ value: '', label: '跟随默认模型' }];
    const seen = new Set(['']);
    (ns.models || []).forEach(m => {
      if (!m || !m.id) return;
      const value = String(m.id);
      if (seen.has(value)) return;
      seen.add(value);
      const providerLabel = m.provider || m.provider_id || '';
      const isOpaque = value => /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(String(value || ''))
        || /^model_\d{10,}/i.test(String(value || ''));
      const rawId = String(m.model_id || '');
      const opaque = isOpaque(rawId);
      const rawName = [m.name, m.alias, m.upstream_model_id]
        .find(value => value && String(value).trim() && !isOpaque(value)) || '';
      const modelLabel = rawName || (opaque ? `${rawId.slice(0, 8)}…` : (rawId || value));
      opts.push({ value, label: providerLabel ? (providerLabel + ' / ' + modelLabel) : modelLabel });
    });
    if (ns.model && !seen.has(String(ns.model))) {
      const raw = String(ns.model);
      const sep = raw.indexOf('::');
      const provider = sep > 0 ? raw.slice(0, sep) : '';
      const modelId = sep > 0 ? raw.slice(sep + 2) : raw;
      const opaque = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(modelId)
        || /^model_\d{10,}/i.test(modelId);
      const label = opaque
        ? `${provider ? provider + ' / ' : ''}${modelId.slice(0, 8)}…（当前配置）`
        : raw + '（当前配置）';
      opts.push({ value: raw, label });
    }
    return opts;
  }

  function renderNewSessionHtml(state) {
    const ns = (state && state.newSession) || { mode: '', permission: '', model: '', models: [] };
    const saving = Boolean(ns.saving);
    const busyStar = saving ? starHtml() + ' ' : '';
    return '<div class="ba-settings-section" data-new-session-section>'
      + '<div class="ba-settings-toolbar"><h3 class="ba-settings-heading">新对话默认</h3>'
      + '<div class="ba-settings-actions">'
      + '<button type="button" class="blora-button" data-variant="outline" data-action="reset-new-session"' + (saving ? ' disabled' : '') + '>恢复跟随默认</button>'
      + '<button type="button" class="blora-button" data-variant="primary" data-action="save-new-session"' + (saving ? ' disabled' : '') + '>'
      + busyStar + (saving ? '正在保存' : '保存') + '</button>'
      + '</div></div>'
      + renderNotice(state)
      + '<section class="ba-settings-card ba-settings-rows-card">'
      + '<div class="ba-settings-row"><div class="ba-settings-row__text">'
      + '<span class="ba-settings-label">默认模型</span><span class="ba-settings-hint">新对话默认使用的模型，未选择时跟随全局默认</span></div>'
      + '<select class="blora-input ba-settings-select" data-new-session-field="model"' + (saving ? ' disabled' : '') + '>'
      + optionsHtml(newSessionModelOptions(ns), ns.model || '') + '</select></div>'
      + '<div class="ba-settings-row"><div class="ba-settings-row__text">'
      + '<span class="ba-settings-label">运行模式</span><span class="ba-settings-hint">新建对话默认进入的交互模式</span></div>'
      + '<select class="blora-input ba-settings-select" data-new-session-field="mode"' + (saving ? ' disabled' : '') + '>'
      + optionsHtml(NEW_SESSION_MODE_OPTIONS, ns.mode || '') + '</select></div>'
      + '<div class="ba-settings-row"><div class="ba-settings-row__text">'
      + '<span class="ba-settings-label">权限模式</span><span class="ba-settings-hint">控制新对话执行工具时的审批策略</span></div>'
      + '<select class="blora-input ba-settings-select" data-new-session-field="permission"' + (saving ? ' disabled' : '') + '>'
      + optionsHtml(NEW_SESSION_PERMISSION_OPTIONS, ns.permission || '') + '</select></div>'
      + '</section>'
      + '<p class="ba-settings-footnote">保存后应用于下次新建的对话；「恢复跟随默认」会清除本页的覆盖设置。</p>'
      + '</div>';
  }

  const SETTINGS_SECTION_LABELS = [
    ['new-session', '新对话默认'],
    ['channels', '消息渠道'],
    ['snowluma', 'SnowLuma'],
    ['updates', '自动更新'],
    ['about', '关于'],
  ];

  function renderMobileNav(state) {
    const current = (state && state.section) || 'channels';
    return SETTINGS_SECTION_LABELS.map(([key, label]) =>
      '<button type="button" class="ba-settings-mobile-tab" data-active="' + (current === key ? 'true' : 'false') + '" data-action="switch-section" data-section="' + key + '">' + label + '</button>'
    ).join('');
  }

  function renderBody(state) {
    if (state.section === 'snowluma') {
      const slApi = (typeof window !== 'undefined' && window.BloraSnowLuma) || (typeof require === 'function' ? require('./ba-snowluma.js') : null);
      if (slApi && typeof slApi.renderBody === 'function') {
        return slApi.renderBody(state.snowluma || {});
      }
      return '<div class="ba-settings-empty">正在加载 SnowLuma 面板…</div>';
    }
    if (state.section === 'about') return renderAboutHtml(state);
    if (state.section === 'new-session') return renderNewSessionHtml(state);
    if (state.section === 'updates') return renderUpdatesHtml(state);
    switch (state.sub) {
      case 'add': return renderAddPickerHtml();
      case 'form': return renderFormHtml(state);
      case 'qr': return renderQrHtml(state);
      case 'pairing': return renderPairingHtml(state);
      case 'groups': return renderGroupAuthHtml(state);
      default: return renderListHtml(state);
    }
  }

  // -------------------------------------------------------------------------
  // Controller (browser only)
  // -------------------------------------------------------------------------

  function createController(modal, initialSection) {
    const root = modal.element;
    const state = {
      section: (initialSection === 'about' || initialSection === 'new-session' || initialSection === 'snowluma' || initialSection === 'updates') ? initialSection : 'channels',
      updates: { status: null, busy: '', error: null, notice: null, confirmAction: null },
      sub: 'list',
      newSession: { loading: false, saving: false, loaded: false, mode: '', permission: '', model: '', models: [] },
      snowluma: { mode: 'panel', step: 1, form: null, status: null, job: null, logs: [], notice: null, loading: false, panelBusy: false, testing: false, revealSecret: false },
      items: [],
      pairing: { pending: [], approved: [] },
      groups: { pending: [], approved: [] },
      pairingFilter: '',
      navQuery: '',
      highlightAllowAll: false,
      loading: false,
      busy: '',
      notice: null,
      form: null,
      formIsEdit: false,
      formPreviews: null,
      qr: null,
      expandedPermissions: {},
    };

    let starTick = 0;
    let closed = false;
    let qrTimer = null;
    let qrPollInFlight = false;
    let qrSignature = '';
    let autoReturnTimer = null;
    let quietInFlight = false;
    let pointerActiveUntil = 0;

    async function csrf(extra) {
      if (window.app && typeof window.app._csrfHeaders === 'function') {
        try { return await window.app._csrfHeaders(extra); } catch (_) { /* fall through */ }
      }
      return extra;
    }

    async function request(path, options) {
      const opts = options || {};
      const headers = await csrf(opts.body ? { 'Content-Type': 'application/json' } : {});
      const response = await fetch(path, {
        credentials: 'same-origin',
        method: opts.method || 'GET',
        body: opts.body ? JSON.stringify(opts.body) : undefined,
        headers,
      });
      const text = await response.text();
      let data = null;
      if (text) {
        try { data = JSON.parse(text); } catch (_) { data = { error: text.slice(0, 200) }; }
      }
      if (!response.ok) {
        let msg = (data && (data.error || data.message)) || '';
        if (typeof msg !== 'string') msg = JSON.stringify(msg);
        if (response.status === 401) {
          msg = '当前 daemon 开启了访问令牌鉴权，请先完成登录或解锁后再管理渠道。';
        } else if (!msg) {
          msg = '请求失败 (HTTP ' + response.status + ')';
        }
        const err = new Error(msg);
        err.status = response.status;
        throw err;
      }
      return data;
    }

    function bodyHost() {
      return root.querySelector('[data-settings-body]');
    }

    function applyNavFilter() {
      const sidebarList = typeof document !== 'undefined' && document.getElementById
        ? document.getElementById('baHistoryList') : null;
      if (!sidebarList || typeof sidebarList.querySelectorAll !== 'function') return;
      const q = String(state.navQuery || '').trim().toLowerCase();
      let visibleCount = 0;
      sidebarList.querySelectorAll('.ba-settings-nav__item').forEach(item => {
        const hit = !q || String(item.textContent || '').toLowerCase().includes(q);
        item.hidden = !hit;
        if (hit) visibleCount += 1;
      });
      sidebarList.querySelectorAll('.ba-settings-nav__group').forEach(group => {
        let next = group.nextElementSibling;
        let anyVisible = false;
        while (next && !(next.classList && next.classList.contains('ba-settings-nav__group'))
          && !(next.hasAttribute && next.hasAttribute('data-settings-nav-empty'))) {
          if (next.classList && next.classList.contains('ba-settings-nav__item') && !next.hidden) anyVisible = true;
          next = next.nextElementSibling;
        }
        group.hidden = q ? !anyVisible : false;
      });
      sidebarList.querySelectorAll('[data-settings-nav-empty]').forEach(empty => { empty.hidden = visibleCount > 0; });
    }

    function syncMobileNav() {
      if (typeof root.querySelector !== 'function') return;
      const host = root.querySelector('[data-settings-mobile-nav]');
      if (host) host.innerHTML = renderMobileNav(state);
    }

    function syncSidebarNav() {
      const pageApi = window.BloraAgentPage;
      if (pageApi && typeof pageApi.renderSettingsSidebar === 'function') {
        pageApi.renderSettingsSidebar(state);
        applyNavFilter();
        return;
      }
      const list = typeof document !== 'undefined' && document.getElementById
        ? document.getElementById('baHistoryList') : null;
      if (list) list.innerHTML = renderNav(state);
      applyNavFilter();
    }

    function render() {
      if (closed) return;
      const host = bodyHost();
      if (host) host.innerHTML = renderBody(state);
      const badge = root.querySelector('[data-nav-pairing-count]');
      if (badge) {
        badge.textContent = state.pairing.pending.length ? String(state.pairing.pending.length) : '';
        badge.hidden = !state.pairing.pending.length;
      }
      syncSidebarNav();
      syncMobileNav();
    }

    function stopQrTimer() {
      if (qrTimer) { clearInterval(qrTimer); qrTimer = null; }
      if (autoReturnTimer) { clearTimeout(autoReturnTimer); autoReturnTimer = null; }
    }

    async function refreshPairing() {
      try {
        const data = await request('/api/channels/pairing');
        state.pairing = {
          pending: (data && data.pending) || [],
          approved: (data && data.approved) || [],
        };
        if (state.sub === 'list' || state.sub === 'pairing') render();
      } catch (_) { /* keep old snapshot */ }
    }

    async function refreshGroups() {
      try {
        const data = await request('/api/channels/groups');
        state.groups = {
          pending: (data && data.pending) || [],
          approved: (data && data.approved) || [],
        };
      } catch (_) { /* keep old snapshot */ }
    }

    async function refreshAll(showToastNotice) {
      state.loading = true;
      if (state.sub === 'list') render();
      try {
        const [listRes] = await Promise.all([
          request('/api/channels'),
          refreshPairing(),
          refreshGroups(),
        ]);
        state.items = Array.isArray(listRes) ? listRes : ((listRes && listRes.channels) || []);
        if (showToastNotice) state.notice = { text: '已刷新', tone: 'success' };
      } catch (err) {
        state.notice = { text: err.message || '读取渠道失败', tone: 'danger' };
      } finally {
        state.loading = false;
        if (state.sub === 'list' || state.sub === 'pairing' || state.sub === 'groups' || state.section === 'about') render();
      }
    }

    async function startQr(kind, targetChannelId) {
      stopQrTimer();
      qrSignature = '';
      state.qr = {
        kind,
        loginId: '',
        qrUrl: '',
        qrSvg: '',
        status: 'loading',
        message: '正在生成二维码…',
        targetChannelId: targetChannelId || '',
        resultChannelId: '',
      };
      state.sub = 'qr';
      render();
      try {
        const path = kind === 'weixin' ? '/api/channels/weixin/qr/start' : '/api/channels/feishu/onboard/start';
        const data = await request(path, {
          method: 'POST',
          body: { channelId: targetChannelId || null },
        });
        if (!data || !data.loginId) throw new Error('服务端未返回登录会话 ID');
        state.qr.loginId = data.loginId;
        state.qr.qrUrl = data.qrUrl || '';
        state.qr.qrSvg = data.qrSvg || '';
        state.qr.deadlineMs = Number(data.expiresAtMs) || (Date.now() + 300000);
        state.qr.status = 'wait';
        state.qr.message = '';
        render();
        qrTimer = setInterval(pollQrOnce, 2000);
      } catch (err) {
        state.qr.status = 'failed';
        state.qr.message = err.message || '获取二维码失败';
        render();
      }
    }

    async function pollQrOnce() {
      const qr = state.qr;
      if (closed || !qr || !qr.loginId || qrPollInFlight) return;
      if (qr.status === 'confirmed' || qr.status === 'failed') return;
      qrPollInFlight = true;
      try {
        const path = (qr.kind === 'weixin' ? '/api/channels/weixin/qr/' : '/api/channels/feishu/onboard/') + encodeURIComponent(qr.loginId);
        const data = await request(path);
        if (!data) return;
        const sig = [data.status, data.qrSvg || '', data.channelId || '', data.message || ''].join('|');
        qr.status = data.status || qr.status;
        if (data.qrUrl) qr.qrUrl = data.qrUrl;
        if (data.qrSvg && data.qrSvg !== qr.qrSvg) {
          qr.qrSvg = data.qrSvg;
          qr.deadlineMs = Date.now() + 300000;
        }
        if (data.channelId) qr.resultChannelId = data.channelId;
        qr.message = data.message || '';
        if (qr.status === 'confirmed') {
          stopQrTimer();
          await refreshPairing();
          try {
            const listRes = await request('/api/channels');
            state.items = Array.isArray(listRes) ? listRes : ((listRes && listRes.channels) || []);
          } catch (_) { /* ignore */ }
          state.notice = { text: '扫码成功！渠道已保存并启动。', tone: 'success' };
          render();
          autoReturnTimer = setTimeout(() => {
            autoReturnTimer = null;
            if (!closed && state.sub === 'qr' && state.qr && state.qr.status === 'confirmed') {
              state.sub = 'list';
              render();
            }
          }, 2600);
        } else if (sig !== qrSignature && state.sub === 'qr') {
          qrSignature = sig;
          render();
        }
      } catch (err) {
        qr.message = err.message || qr.message;
      } finally {
        qrPollInFlight = false;
      }
    }

    function syncFormFromDom() {
      if (!state.form || state.sub !== 'form') return;
      root.querySelectorAll('[data-field]').forEach(el => {
        const key = el.getAttribute('data-field');
        if (!(key in state.form)) return;
        state.form[key] = el.type === 'checkbox' ? el.checked : el.value;
      });
    }

    function applyNewSessionPrefs(data) {
      const d = data || {};
      const provider = String(d.new_session_provider || '');
      const model = String(d.new_session_model || '');
      state.newSession.mode = String(d.new_session_mode || '');
      state.newSession.permission = String(d.new_session_permission_mode || '');
      state.newSession.model = model ? (provider ? (provider + '::' + model) : model) : '';
      state.newSession.loaded = true;
    }

    function emitNewSessionDefaults(data) {
      try {
        if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function') {
          const payload = data || {};
          window.dispatchEvent(new CustomEvent('ba:new-session-defaults', {
            detail: {
              mode: String(payload.new_session_mode || ''),
              permission: String(payload.new_session_permission_mode || ''),
              provider: String(payload.new_session_provider || ''),
              model: String(payload.new_session_model || ''),
            },
          }));
        }
      } catch (_) { /* ignore */ }
    }

    async function refreshNewSession() {
      if (state.newSession.loading) return;
      state.newSession.loading = true;
      render();
      try {
        const data = await request('/api/tui/preferences');
        applyNewSessionPrefs(data);
      } catch (err) {
        state.notice = { text: '读取新对话默认设置失败：' + (err.message || err), tone: 'danger' };
      }
      try {
        const list = await request('/api/user/models');
        state.newSession.models = Array.isArray(list) ? list : ((list && list.models) || []);
      } catch (_) {
        state.newSession.models = [];
      }
      state.newSession.loading = false;
      if (state.section === 'new-session') render();
    }

    function readNewSessionDom() {
      root.querySelectorAll('[data-new-session-field]').forEach(el => {
        const field = el.getAttribute('data-new-session-field');
        if (field === 'model') state.newSession.model = el.value || '';
        if (field === 'mode') state.newSession.mode = el.value || '';
        if (field === 'permission') state.newSession.permission = el.value || '';
      });
    }

    async function saveNewSessionDefaults(reset) {
      readNewSessionDom();
      const ns = state.newSession;
      let provider = '';
      let model = '';
      const modelKey = reset ? '' : String(ns.model || '');
      if (modelKey) {
        const found = (ns.models || []).find(m => m && m.id === modelKey);
        if (found) {
          provider = String(found.provider_id || '');
          model = String(found.model_id || modelKey);
        } else {
          const sep = modelKey.indexOf('::');
          if (sep > 0) {
            provider = modelKey.slice(0, sep);
            model = modelKey.slice(sep + 2);
          } else {
            const slash = modelKey.indexOf('/');
            if (slash > 0) {
              provider = modelKey.slice(0, slash);
              model = modelKey.slice(slash + 1);
            } else {
              model = modelKey;
            }
          }
        }
      }
      ns.saving = true;
      state.notice = null;
      render();
      try {
        const body = {
          new_session_mode: reset ? '' : (ns.mode || ''),
          new_session_permission_mode: reset ? '' : (ns.permission || ''),
          new_session_provider: provider,
          new_session_model: model,
        };
        const saved = await request('/api/tui/preferences', { method: 'POST', body });
        applyNewSessionPrefs(saved);
        ns.loaded = true;
        state.notice = {
          text: reset ? '已恢复为跟随系统默认' : '已保存「新对话默认」设置，下次新建对话生效',
          tone: 'success',
        };
        emitNewSessionDefaults(saved);
      } catch (err) {
        state.notice = { text: err.message || '保存新对话默认设置失败', tone: 'danger' };
      } finally {
        ns.saving = false;
      }
      render();
    }


    async function refreshUpdates(forceBusy) {
      if (forceBusy) state.updates.busy = state.updates.busy || 'load';
      render();
      try {
        state.updates.status = await request('/api/update/status');
        state.updates.error = null;
      } catch (err) {
        state.updates.error = err.message || '读取更新状态失败';
      } finally {
        if (state.updates.busy === 'load') state.updates.busy = '';
      }
      if (state.section === 'updates') render();
    }

    async function handleUpdateAction(action) {
      const u = state.updates;
      if (u.busy) return;
      u.notice = null;
      u.error = null;
      u.confirmAction = null;
      if (action === 'check') {
        u.busy = 'check';
        render();
        try {
          u.status = await request('/api/update/check', { method: 'POST', body: {} });
          u.notice = u.status && u.status.runtime && u.status.runtime.available_version
            ? ('发现新版本 ' + u.status.runtime.available_version)
            : '检查完成：当前已是最新版本';
        } catch (err) {
          u.error = err.message || '检查更新失败';
        } finally {
          u.busy = '';
          if (state.section === 'updates') render();
        }
        return;
      }
      if (action === 'apply') {
        u.busy = 'apply';
        render();
        try {
          const res = await request('/api/update/apply', { method: 'POST', body: { force: false } });
          u.notice = '已开始更新到 ' + ((res && res.target) || '最新版本') + '，后台 daemon 重启完成后页面会自动重连。';
        } catch (err) {
          u.error = err.message || '启动更新失败';
        } finally {
          u.busy = '';
          if (state.section === 'updates') render();
        }
        return;
      }
      if (action === 'rollback') {
        u.busy = 'rollback';
        render();
        try {
          await request('/api/update/rollback', { method: 'POST', body: {} });
          u.notice = '已开始回滚到上一版本，后台 daemon 重启完成后页面会自动重连。';
        } catch (err) {
          u.error = err.message || '启动回滚失败';
        } finally {
          u.busy = '';
          if (state.section === 'updates') render();
        }
      }
    }

    async function handleAction(action, ds, trigger) {
      switch (action) {
        case 'switch-section':
          switchSection(ds.section);
          break;
        case 'snowluma-wizard':
          switchSection('snowluma');
          await handleSlAction('open-wizard', ds || {}, trigger);
          break;
        case 'sl-action':
          await handleSlAction(ds.slAction || ds.action || '', ds || {}, trigger);
          break;
        case 'save-new-session':
          await saveNewSessionDefaults(false);
          break;
        case 'update-refresh':
          await refreshUpdates(false);
          break;
        case 'update-option': {
          const field = ds.field || '';
          const value = ds.value || '';
          if (!field || !value || state.updates.busy) break;
          state.updates.busy = 'config';
          render();
          const body = {};
          if (field === 'mode') body.mode = value;
          if (field === 'channel') body.channel = value;
          try {
            state.updates.status = await request('/api/update/config', { method: 'PUT', body });
            state.updates.notice = '自动更新配置已保存';
            state.updates.error = null;
          } catch (err) {
            state.updates.error = err.message || '保存配置失败';
          } finally {
            state.updates.busy = '';
            if (state.section === 'updates') render();
          }
          break;
        }
        case 'update-check':
          await handleUpdateAction('check');
          break;
        case 'update-apply':
          if (state.updates.confirmAction !== 'apply') {
            state.updates.confirmAction = 'apply';
            render();
            break;
          }
          await handleUpdateAction('apply');
          break;
        case 'update-rollback':
          if (state.updates.confirmAction !== 'rollback') {
            state.updates.confirmAction = 'rollback';
            render();
            break;
          }
          await handleUpdateAction('rollback');
          break;
        case 'reset-new-session':
          await saveNewSessionDefaults(true);
          break;
        case 'switch-sub':
          stopQrTimer();
          state.pairingFilter = '';
          state.sub = (ds.sub === 'pairing' || ds.sub === 'groups') ? ds.sub : 'list';
          render();
          if (state.sub === 'pairing') refreshPairing();
          if (state.sub === 'groups') refreshGroups();
          break;
        case 'filter-pairing':
          stopQrTimer();
          state.pairingFilter = ds.id || '';
          state.sub = 'pairing';
          render();
          refreshPairing();
          break;
        case 'clear-pairing-filter':
          state.pairingFilter = '';
          render();
          break;
        case 'open-add':
          state.sub = 'add';
          state.notice = null;
          render();
          break;
        case 'pick-manual': {
          const platform = ds.platform || 'feishu';
          state.form = emptyForm(platform, uniqueChannelId(platform, state.items));
          state.formIsEdit = false;
          state.formPreviews = null;
          state.notice = null;
          state.sub = 'form';
          render();
          break;
        }
        case 'back-list':
          syncFormFromDom();
          stopQrTimer();
          state.sub = 'list';
          state.busy = '';
          render();
          break;
        case 'refresh':
          await refreshAll(true);
          break;
        case 'toggle-permissions': {
          const id = ds.id || '';
          if (!id) break;
          if (!state.expandedPermissions) state.expandedPermissions = {};
          state.expandedPermissions[id] = !state.expandedPermissions[id];
          render();
          break;
        }
        case 'edit-channel': {
          const item = (state.items || []).find(i => i.config && i.config.id === ds.id);
          if (!item) return;
          state.form = formFromStatus(item);
          state.formIsEdit = true;
          const p = item.config.platform;
          state.formPreviews = {
            [p]: p === 'weixin' || p === 'snowluma' ? item.tokenPreview : p === 'feishu' ? item.appSecretPreview : p === 'wecom' ? item.secretPreview : item.passwordPreview,
          };
          state.notice = null;
          state.sub = 'form';
          render();
          break;
        }
        case 'start-qr':
          await startQr(ds.kind === 'feishu' ? 'feishu' : 'weixin', ds.channelId || '');
          break;
        case 'retry-qr':
          if (state.qr) await startQr(state.qr.kind, state.qr.targetChannelId);
          break;
        case 'copy-qr-url':
          try {
            await navigator.clipboard.writeText((state.qr && state.qr.qrUrl) || '');
            state.notice = { text: '扫码链接已复制到剪贴板', tone: 'success' };
          } catch (_) {
            state.notice = { text: '当前环境无法直接写剪贴板，请手动复制上方链接文本', tone: 'info' };
          }
          render();
          break;
        case 'toggle-secret': {
          if (!state.form) syncFormFromDom();
          const row = trigger && trigger.closest ? trigger.closest('.ba-settings-input-row') : null;
          const input = row && row.querySelector('input');
          if (input) {
            const next = input.type === 'password' ? 'text' : 'password';
            input.type = next;
            trigger.textContent = next === 'password' ? '显示' : '隐藏';
          }
          break;
        }
        case 'save-form': {
          syncFormFromDom();
          const errMsg = validateFormClient(state.form);
          if (errMsg) {
            state.highlightAllowAll = /允许所有用户/.test(errMsg);
            state.notice = { text: errMsg, tone: 'danger' };
            render();
            if (state.highlightAllowAll) {
              try {
                const box = root.querySelector('[data-field="allowAllUsers"]');
                const field = box && box.closest ? box.closest('.ba-settings-field') : null;
                field?.scrollIntoView?.({ block: 'center', behavior: 'smooth' });
              } catch (_) { /* non-DOM environment */ }
            }
            return;
          }
          state.highlightAllowAll = false;
          state.busy = '正在保存…';
          state.notice = { text: '正在保存配置并热应用…', tone: 'busy' };
          render();
          try {
            const payload = buildChannelPayload(state.form);
            if (state.formIsEdit) {
              await request('/api/channels/' + encodeURIComponent(state.form.id), { method: 'PUT', body: payload });
            } else {
              await request('/api/channels', { method: 'POST', body: payload });
            }
            state.busy = '';
            state.notice = { text: '渠道「' + state.form.id + '」已保存并应用', tone: 'success' };
            state.sub = 'list';
            await refreshAll(false);
          } catch (err) {
            state.busy = '';
            state.notice = { text: err.message || '保存失败', tone: 'danger' };
            render();
          }
          break;
        }
        case 'toggle-channel': {
          const start = ds.start === '1';
          try {
            await request('/api/channels/' + encodeURIComponent(ds.id) + (start ? '/start' : '/stop'), { method: 'POST' });
            state.notice = { text: start ? '已启动渠道' : '已停止渠道', tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '操作失败', tone: 'danger' };
          }
          await refreshAll(false);
          break;
        }
        case 'restart-channel':
          try {
            await request('/api/channels/' + encodeURIComponent(ds.id) + '/restart', { method: 'POST' });
            state.notice = { text: '已请求重启渠道', tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '重启失败', tone: 'danger' };
          }
          await refreshAll(false);
          break;
        case 'delete-channel': {
          const dlgApi = dialogApi();
          const confirmed = dlgApi && typeof dlgApi.confirm === 'function'
            ? await dlgApi.confirm('删除渠道', '确定要删除渠道「' + ds.id + '」吗？配置会被删除，运行中的连接也会停止。', { danger: true, confirmText: '删除', cancelText: '取消' })
            : false;
          if (!confirmed) return;
          try {
            await request('/api/channels/' + encodeURIComponent(ds.id), { method: 'DELETE' });
            state.notice = { text: '已删除渠道「' + ds.id + '」', tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '删除失败', tone: 'danger' };
          }
          await refreshAll(false);
          break;
        }
        case 'group-approve': {
          const key = ds.channelId + '|' + ds.groupId;
          const sel = root.querySelector('[data-group-approve-scope="' + key + '"]');
          const memberScope = sel && sel.value === 'all' ? 'all' : 'authorized';
          try {
            await request('/api/channels/groups', { method: 'POST', body: { channelId: ds.channelId, groupId: ds.groupId, memberScope } });
            state.notice = { text: '已批准群 ' + ds.groupId + '（' + (memberScope === 'all' ? '所有人可用' : '仅私聊已授权成员可用') + '）', tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '批准群失败', tone: 'danger' };
          }
          await refreshGroups();
          render();
          break;
        }
        case 'group-scope-save': {
          const sel = root.querySelector('[data-group-scope-select][data-group-id="' + ds.groupId + '"]');
          const memberScope = sel && sel.value === 'all' ? 'all' : 'authorized';
          try {
            await request('/api/channels/groups/scope', { method: 'POST', body: { channelId: ds.channelId, groupId: ds.groupId, memberScope } });
            state.notice = { text: '已切换群 ' + ds.groupId + ' 为「' + (memberScope === 'all' ? '所有人可用' : '仅私聊已授权成员可用') + '」', tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '切换范围失败', tone: 'danger' };
          }
          await refreshGroups();
          render();
          break;
        }
        case 'group-revoke': {
          const dlgApi = dialogApi();
          const okRevoke = dlgApi && typeof dlgApi.confirm === 'function'
            ? await dlgApi.confirm('撤销群授权', '确定撤销或移除群「' + ds.groupId + '」的授权吗？撤销后群内 @ 将提示本群未授权。', { danger: true, confirmText: '确定撤销' })
            : true;
          if (!okRevoke) break;
          try {
            await request('/api/channels/groups/revoke', { method: 'POST', body: { channelId: ds.channelId, groupId: ds.groupId } });
            state.notice = { text: '已撤销/移除群 ' + ds.groupId, tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '撤销失败', tone: 'danger' };
          }
          await refreshGroups();
          render();
          break;
        }
        case 'group-add-manual': {
          const chSel = root.querySelector('[data-group-add-channel]');
          const gidInput = root.querySelector('[data-group-add-id]');
          const scSel = root.querySelector('[data-group-add-scope]');
          const channelId = chSel ? chSel.value : '';
          const groupId = gidInput && gidInput.value ? gidInput.value.trim() : '';
          const memberScope = scSel && scSel.value === 'all' ? 'all' : 'authorized';
          if (!channelId || !groupId) {
            state.notice = { text: '请选择渠道并填写群 ID', tone: 'danger' };
            render();
            return;
          }
          try {
            await request('/api/channels/groups', { method: 'POST', body: { channelId, groupId, memberScope } });
            state.notice = { text: '已添加并批准群 ' + groupId, tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '添加群失败', tone: 'danger' };
          }
          await refreshGroups();
          render();
          break;
        }
        case 'pairing-approve':
          try {
            await request('/api/channels/pairing/approve', {
              method: 'POST',
              body: { channelId: ds.channelId, userId: ds.userId },
            });
            state.notice = { text: '已批准用户 ' + ds.userId, tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '批准失败', tone: 'danger' };
          }
          await refreshPairing();
          render();
          break;
        case 'approve-by-code': {
          const channelSelect = root.querySelector('[data-pairing-code-channel]');
          const codeInput = root.querySelector('[data-pairing-code-input]');
          const channelId = channelSelect ? channelSelect.value : '';
          const code = codeInput ? codeInput.value.trim() : '';
          if (!channelId || !code) {
            state.notice = { text: '请选择渠道并填写 8 位配对码', tone: 'danger' };
            render();
            return;
          }
          try {
            await request('/api/channels/pairing/approve', {
              method: 'POST',
              body: { channelId, code },
            });
            state.notice = { text: '配对码验证通过，用户已批准', tone: 'success' };
            await refreshPairing();
          } catch (err) {
            state.notice = { text: err.message || '配对码无效或已过期', tone: 'danger' };
          }
          render();
          break;
        }
        case 'pairing-revoke': {
          const dlgApi = dialogApi();
          const confirmed = dlgApi && typeof dlgApi.confirm === 'function'
            ? await dlgApi.confirm('撤销授权', '确定撤销用户 ' + ds.userId + ' 在渠道 ' + ds.channelId + ' 的访问权限吗？', { danger: true, confirmText: '撤销', cancelText: '取消' })
            : false;
          if (!confirmed) return;
          try {
            await request('/api/channels/pairing/revoke', {
              method: 'POST',
              body: { channelId: ds.channelId, userId: ds.userId },
            });
            state.notice = { text: '已撤销该用户授权', tone: 'success' };
          } catch (err) {
            state.notice = { text: err.message || '撤销失败', tone: 'danger' };
          }
          await refreshPairing();
          render();
          break;
        }
        case 'close':
          modal.close();
          break;
        default:
          break;
      }
    }

    const onRootKeydown = event => {
      if (event.key !== 'Escape' || closed) return;
      const target = event.target;
      const tag = target && target.tagName ? String(target.tagName).toUpperCase() : '';
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
      if (state.section === 'channels' && state.sub !== 'list') {
        stopQrTimer();
        state.sub = 'list';
        state.notice = null;
        render();
        event.preventDefault();
        return;
      }
      if (!state.section || state.section === 'channels' || state.section === 'new-session' || state.section === 'updates' || state.section === 'about' || state.section === 'snowluma') {
        if (state.section !== 'channels' || state.sub === 'list') {
          modal.close();
          event.preventDefault();
        }
      }
    };
    if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
      document.addEventListener('keydown', onRootKeydown);
    }
    const removeKeydown = () => {
      if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
        document.removeEventListener('keydown', onRootKeydown);
      }
    };

    root.addEventListener('click', event => {
      const slBtn = event.target && event.target.closest ? event.target.closest('[data-sl-action]') : null;
      if (slBtn && root.contains(slBtn) && slBtn.getAttribute && slBtn.getAttribute('data-sl-action')) {
        event.preventDefault();
        handleSlAction(slBtn.getAttribute('data-sl-action'), slBtn.dataset || {}, slBtn);
        return;
      }
      const btn = event.target && event.target.closest ? event.target.closest('[data-action]') : null;
      if (!btn || !root.contains(btn)) return;
      event.preventDefault();
      handleAction(btn.getAttribute('data-action'), btn.dataset || {}, btn);
    });

    const sidebarNavHost = typeof document !== 'undefined' && document.getElementById
      ? document.getElementById('baHistoryList') : null;
    const onSidebarNavClick = event => {
      const btn = event.target && event.target.closest ? event.target.closest('[data-action="switch-section"]') : null;
      if (!btn) return;
      event.preventDefault();
      handleAction('switch-section', btn.dataset || {}, btn);
    };
    const onSidebarNavInput = event => {
      const el = event.target;
      if (!el || !el.getAttribute || !(el.hasAttribute ? el.hasAttribute('data-settings-search') : el.getAttribute('data-settings-search') !== null)) return;
      state.navQuery = el.value || '';
      applyNavFilter();
    };
    if (sidebarNavHost && typeof sidebarNavHost.addEventListener === 'function') {
      sidebarNavHost.addEventListener('click', onSidebarNavClick);
      sidebarNavHost.addEventListener('input', onSidebarNavInput);
    }


    function slApi() {
      return (typeof window !== 'undefined' && window.BloraSnowLuma)
        || (typeof require === 'function' ? require('./ba-snowluma.js') : null);
    }

    function ensureSlForm() {
      const api = slApi();
      if (!state.snowluma.form && api) {
        state.snowluma.form = api.formFromStatus(state.snowluma.status || {});
      }
    }

    function syncSlFromDom() {
      ensureSlForm();
      root.querySelectorAll('[data-sl-field]').forEach(el => {
        const key = el.getAttribute('data-sl-field');
        if (!(key in state.snowluma.form)) return;
        state.snowluma.form[key] = el.type === 'checkbox' ? el.checked : el.value;
      });
    }

    async function slRefreshStatus() {
      state.snowluma.loading = true;
      if (state.section === 'snowluma') render();
      try {
        state.snowluma.status = await request('/api/snowluma/deploy/status');
      } catch (err) {
        state.snowluma.notice = { text: err.message || '读取 SnowLuma 状态失败', tone: 'danger' };
      }
      state.snowluma.loading = false;
      if (state.section === 'snowluma') render();
    }

    async function slRefreshLogs() {
      try {
        const res = await request('/api/snowluma/deploy/logs?tail=80');
        state.snowluma.logs = (res && res.lines) || [];
        if (state.section === 'snowluma') render();
      } catch (_) { /* keep old logs */ }
    }

    async function slPollJobUntilDone() {
      const sl = state.snowluma;
      const jobId = sl.job && sl.job.id;
      if (!jobId) return;
      for (let i = 0; i < 600; i++) {
        if (closed) return;
        await new Promise(resolve => setTimeout(resolve, 1000));
        let job = null;
        try {
          job = await request('/api/snowluma/deploy/job/' + encodeURIComponent(jobId));
        } catch (_) { continue; }
        sl.job = job;
        if (state.section === 'snowluma' && sl.step === 4) render();
        if (job.state === 'completed') {
          if (job.detail && job.detail.webuiPassword) {
            sl.status = Object.assign({}, sl.status || {}, { webuiPassword: job.detail.webuiPassword });
          }
          sl.notice = { text: job.message || 'SnowLuma 安装完成', tone: 'success' };
          await slRefreshStatus();
          await slRefreshLogs();
          try {
            const listRes = await request('/api/channels');
            state.items = Array.isArray(listRes) ? listRes : ((listRes && listRes.channels) || []);
          } catch (_) { /* ignore */ }
          sl.step = 5;
          render();
          return;
        }
        if (job.state === 'failed') {
          sl.notice = { text: job.message || 'SnowLuma 部署失败', tone: 'danger' };
          render();
          return;
        }
      }
    }

    async function handleSlAction(action, ds, trigger) {
      const api = slApi();
      if (!api) return;
      const sl = state.snowluma;
      ensureSlForm();
      if (action === 'toggle-secret') {
        const row = trigger && trigger.closest ? trigger.closest('.ba-settings-input-row') : null;
        const input = row && row.querySelector('input');
        if (input) {
          const next = input.type === 'password' ? 'text' : 'password';
          input.type = next;
          trigger.textContent = next === 'password' ? '显示' : '隐藏';
        }
        return;
      }
      syncSlFromDom();
      if (sl.form.method === 'docker' && sl.status && sl.status.platform && sl.status.platform.nativeSupported === false) {
        sl.form.knownUnsupported = false;
      } else if (sl.status && sl.status.platform && sl.status.platform.nativeSupported === false) {
        sl.form.knownUnsupported = true;
      }

      switch (action) {
        case 'back-panel':
          sl.mode = 'panel';
          sl.job = null;
          sl.notice = null;
          await slRefreshStatus();
          await slRefreshLogs();
          break;
        case 'open-wizard':
          sl.mode = 'wizard';
          sl.step = 1;
          sl.job = null;
          sl.testResult = null;
          sl.notice = null;
          sl.form = api.formFromStatus(sl.status || {});
          await slRefreshStatus();
          render();
          break;
        case 'prev-step':
          sl.step = Math.max(1, (sl.step || 1) - 1);
          sl.notice = null;
          render();
          break;
        case 'next-step':
          if (sl.step <= 3) {
            const err = api.validateWizardStep(sl.step, sl.form);
            if (err) {
              sl.notice = { text: err, tone: 'danger' };
              render();
              return;
            }
          }
          if (sl.step === 3) {
            sl.step = 4;
            sl.job = { id: '', state: 'running', stage: 'prepare', progress: 1, message: '正在提交部署任务…' };
            sl.notice = null;
            render();
            try {
              const job = await request('/api/snowluma/deploy/install', { method: 'POST', body: api.buildInstallPayload(sl.form) });
              sl.job = job;
              render();
              await slPollJobUntilDone();
            } catch (err) {
              sl.job = { id: '', state: 'failed', progress: 0, message: err.message || '提交部署失败' };
              sl.notice = { text: err.message || '提交部署失败', tone: 'danger' };
              render();
            }
            return;
          }
          sl.step = Math.min(7, (sl.step || 1) + 1);
          if (sl.step === 5 || sl.step === 6) {
            await slRefreshStatus();
            await slRefreshLogs();
          }
          render();
          break;
        case 'advance-after-download':
          if (sl.job && sl.job.state === 'completed') {
            sl.step = 5;
            await slRefreshStatus();
            await slRefreshLogs();
          }
          render();
          break;
        case 'cancel-job':
          await request('/api/snowluma/deploy/cancel', { method: 'POST', body: {} });
          break;
        case 'refresh-status':
          await slRefreshStatus();
          await slRefreshLogs();
          break;
        case 'refresh-logs':
          await slRefreshLogs();
          break;
        case 'toggle-status-command': {
          const enabled = ds.enabled === 'true';
          sl.panelBusy = true;
          render();
          try {
            const res = await request('/api/snowluma/deploy/status-command', {
              method: 'POST',
              body: { enabled },
            });
            sl.notice = {
              text: (res && res.message) || (enabled ? '已开启 #sl 状态回复' : '已关闭 #sl 状态回复'),
              tone: 'success',
            };
          } catch (err) {
            sl.notice = { text: err.message || '更新 #sl 状态回复设置失败', tone: 'danger' };
          } finally {
            sl.panelBusy = false;
            await slRefreshStatus();
            await slRefreshLogs();
            render();
          }
          break;
        }
        case 'process-start':
        case 'process-stop':
        case 'process-restart': {
          const verb = action.slice('process-'.length);
          sl.panelBusy = true;
          render();
          try {
            const res = await request('/api/snowluma/deploy/' + verb, { method: 'POST', body: {} });
            sl.notice = { text: (res && res.message) || '操作完成', tone: 'success' };
          } catch (err) {
            sl.notice = { text: err.message || '进程操作失败', tone: 'danger' };
          } finally {
            sl.panelBusy = false;
            await slRefreshStatus();
            await slRefreshLogs();
          }
          break;
        }
        case 'upgrade': {
          sl.panelBusy = true;
          render();
          try {
            const job = await request('/api/snowluma/deploy/upgrade', {
              method: 'POST',
              body: { mirror: sl.form && sl.form.mirror, githubRepo: sl.form && sl.form.githubRepo },
            });
            sl.job = job;
            sl.mode = 'wizard';
            sl.step = 4;
            render();
            await slPollJobUntilDone();
          } catch (err) {
            sl.panelBusy = false;
            sl.notice = { text: err.message || '升级失败', tone: 'danger' };
            render();
          } finally {
            sl.panelBusy = false;
          }
          break;
        }
        case 'rollback': {
          sl.panelBusy = true;
          render();
          try {
            const res = await request('/api/snowluma/deploy/rollback', { method: 'POST', body: {} });
            sl.notice = { text: '已回滚到 v' + (res.version || ''), tone: 'success' };
          } catch (err) {
            sl.notice = { text: err.message || '回滚失败', tone: 'danger' };
          } finally {
            sl.panelBusy = false;
            await slRefreshStatus();
          }
          break;
        }
        case 'uninstall':
          sl.showUninstall = true;
          render();
          break;
        case 'cancel-uninstall':
          sl.showUninstall = false;
          render();
          break;
        case 'confirm-uninstall': {
          sl.panelBusy = true;
          render();
          try {
            await request('/api/snowluma/deploy/uninstall', {
              method: 'POST',
              body: {
                purgeData: Boolean(sl.form.uninstallPurgeData),
                removeChannel: sl.form.uninstallRemoveChannel !== false,
                deleteRuntime: sl.form.uninstallDeleteRuntime !== false,
              },
            });
            sl.notice = { text: 'SnowLuma 卸载已完成', tone: 'success' };
            sl.showUninstall = false;
            await refreshAll(false);
          } catch (err) {
            sl.notice = { text: err.message || '卸载失败', tone: 'danger' };
          } finally {
            sl.panelBusy = false;
            await slRefreshStatus();
          }
          break;
        }
        case 'test-connection':
          sl.testing = true;
          if (state.section === 'snowluma') render();
          try {
            sl.testResult = await request('/api/snowluma/deploy/test', { method: 'POST', body: {} });
          } catch (err) {
            sl.testResult = { ok: false, hint: err.message || '连接测试失败' };
          } finally {
            sl.testing = false;
            render();
          }
          break;
        case 'reveal-secret':
          sl.revealSecret = !sl.revealSecret;
          render();
          break;
        case 'copy-text':
          try {
            await navigator.clipboard.writeText(ds.copy || '');
            sl.notice = { text: '已复制到剪贴板', tone: 'success' };
            render();
          } catch (_) {
            sl.notice = { text: '无法自动写入剪贴板，请手动复制密码', tone: 'info' };
            render();
          }
          break;
        case 'open-webui':
          const targetUrl = ds.autoUrl || ds.url;
          if (typeof window !== 'undefined' && typeof window.open === 'function' && targetUrl) {
            window.open(targetUrl, '_blank', 'noopener');
          }
          break;
        case 'goto-channels':
          state.section = 'channels';
          state.sub = 'list';
          await refreshAll(false);
          render();
          break;
        default:
          break;
      }
    }

    function switchSection(section) {
      syncFormFromDom();
      state.section = (section === 'about' || section === 'new-session' || section === 'snowluma' || section === 'updates') ? section : 'channels';
      if (state.section !== 'updates') state.updates.confirmAction = null;
      render();
      if (state.section === 'new-session') refreshNewSession();
      if (state.section === 'updates') refreshUpdates();
      if (state.section === 'snowluma') {
        slRefreshStatus();
        slRefreshLogs();
      }
    }

    root.addEventListener('input', event => {
      const el = event.target;
      if (!el || !el.getAttribute) return;
      const slKey = el.getAttribute('data-sl-field');
      if (slKey && state.snowluma.form) {
        state.snowluma.form[slKey] = el.type === 'checkbox' ? el.checked : el.value;
        render();
      }
      const key = el.getAttribute('data-field');
      if (key && state.form && state.sub === 'form') {
        state.form[key] = el.type === 'checkbox' ? el.checked : el.value;
        if (key === 'allowAllUsers' && state.form[key]) state.highlightAllowAll = false;
      }
    });

    root.addEventListener('pointermove', () => { pointerActiveUntil = Date.now() + 1500; });
    root.addEventListener('mousedown', () => { pointerActiveUntil = Date.now() + 1500; });

    root.addEventListener('change', event => {
      const el = event.target;
      if (!el || !el.getAttribute) return;
      const slKey = el.getAttribute('data-sl-field');
      if (slKey && state.snowluma.form) {
        state.snowluma.form[slKey] = el.type === 'checkbox' ? el.checked : el.value;
        render();
      }
      const key = el.getAttribute('data-field');
      if (key && state.form && state.sub === 'form') {
        state.form[key] = el.type === 'checkbox' ? el.checked : el.value;
        if (key === 'allowAllUsers' && state.form[key]) state.highlightAllowAll = false;
      }
      const uKey = el.getAttribute('data-update-field');
      if (uKey && state.section === 'updates' && state.updates.status) {
        const body = {};
        body[uKey] = el.value;
        state.updates.busy = 'config';
        render();
        request('/api/update/config', { method: 'PUT', body }).then(() => {
          state.updates.notice = '自动更新配置已保存';
          state.updates.busy = '';
          return refreshUpdates(false);
        }).catch(err => {
          state.updates.busy = '';
          state.updates.error = err.message || '保存配置失败';
          if (state.section === 'updates') render();
        });
        return;
      }
      const nsKey = el.getAttribute('data-new-session-field');
      if (nsKey && state.section === 'new-session') {
        if (nsKey === 'model') state.newSession.model = el.value || '';
        if (nsKey === 'mode') state.newSession.mode = el.value || '';
        if (nsKey === 'permission') state.newSession.permission = el.value || '';
      }
    });

    render();
    refreshAll(false);
    if (state.section === 'new-session') refreshNewSession();

    async function quietRefreshStatus() {
      if (closed || quietInFlight || state.loading || state.busy) return;
      if (state.section !== 'channels' || (state.sub !== 'list' && state.sub !== 'pairing' && state.sub !== 'groups')) return;
      if (Date.now() < pointerActiveUntil) return;
      if (typeof document !== 'undefined' && document.hidden) return;
      quietInFlight = true;
      try {
        const [listRes] = await Promise.all([request('/api/channels'), refreshPairingCountOnly()]);
        if (closed) return;
        const nextItems = Array.isArray(listRes) ? listRes : ((listRes && listRes.channels) || []);
        state.items = nextItems;
        if (state.sub !== 'list') return;
        const host = bodyHost();
        const nodes = host && host.querySelectorAll ? Array.from(host.querySelectorAll('[data-channel-card]')) : [];
        const currentIds = nodes.map(n => n.getAttribute('data-channel-card'));
        const patches = planStatusPatch(currentIds, nextItems, state.expandedPermissions);
        let applied = Boolean(patches);
        if (patches && host) {
          for (const p of patches) {
            const safeId = String(p.id).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
            const cell = host.querySelector('[data-state-cell="' + safeId + '"]');
            if (!cell) { applied = false; break; }
            cell.innerHTML = p.badgeHtml;
            const errCell = host.querySelector('[data-error-cell="' + safeId + '"]');
            if (errCell) {
              errCell.innerHTML = p.errorHtml;
              errCell.hidden = !p.errorHtml;
            }
            const permCell = host.querySelector('[data-permission-cell="' + safeId + '"]');
            if (permCell) {
              permCell.innerHTML = p.permissionSummaryHtml || '';
            } else if (p.permissionSummaryHtml) {
              applied = false;
              break;
            }
            const panel = host.querySelector('[data-permissions-panel="' + safeId + '"]');
            if (panel && p.permissionPanelHtml) panel.innerHTML = p.permissionPanelHtml;
          }
        } else {
          applied = false;
        }
        if (!applied) render();
      } catch (_) {
        /* keep silent on transient auto-refresh errors */
      } finally {
        quietInFlight = false;
      }
    }

    async function refreshPairingCountOnly() {
      const data = await request('/api/channels/pairing');
      state.pairing = {
        pending: (data && data.pending) || [],
        approved: (data && data.approved) || [],
      };
      const count = state.pairing.pending.length;
      const badges = typeof document !== 'undefined' && typeof document.querySelectorAll === 'function'
        ? Array.from(document.querySelectorAll('[data-nav-pairing-count]'))
        : [root.querySelector('[data-nav-pairing-count]')].filter(Boolean);
      if (badges.length) {
        for (const badge of badges) {
          badge.textContent = count ? String(count) : '';
          badge.hidden = !count;
        }
      } else {
        syncSidebarNav();
      }
    }

    const starInterval = setInterval(() => {
      if (closed) return;
      starTick += 1;
      const ch = starChar(starTick);
      root.querySelectorAll('[data-star-slot]').forEach(node => { node.textContent = ch; });
      if (state.sub === 'qr' && state.qr && state.qr.status !== 'confirmed' && state.qr.status !== 'failed') {
        const timerNode = root.querySelector('[data-qr-timer]');
        const barNode = root.querySelector('[data-qr-bar]');
        if (timerNode && state.qr.deadlineMs) {
          const remainMs = Math.max(0, state.qr.deadlineMs - Date.now());
          const sec = Math.round(remainMs / 1000);
          timerNode.textContent = sec > 0 ? ('有效期约剩 ' + Math.floor(sec / 60) + ' 分 ' + (sec % 60) + ' 秒') : '二维码即将过期…';
          if (barNode && barNode.style) barNode.style.width = Math.max(0, Math.min(100, Math.round((remainMs / 300000) * 100))) + '%';
        }
      }
    }, 420);

    const quietInterval = setInterval(() => {
      quietRefreshStatus();
      if (!closed && state.section === 'snowluma') {
        const sl = state.snowluma;
        if (sl.job && sl.job.state === 'running') {
          // wizard step 4 polls via slPollJobUntilDone
          return;
        }
        if (!sl.loading && Date.now() >= pointerActiveUntil) {
          request('/api/snowluma/deploy/status').then(data => {
            if (closed || state.section !== 'snowluma') return;
            sl.status = data;
            if (sl.step === 5 || sl.step === 6 || sl.mode === 'panel') render();
          }).catch(() => {});
        }
      }
    }, 5000);

    const cleanup = () => {
      if (closed) return;
      closed = true;
      clearInterval(starInterval);
      clearInterval(quietInterval);
      removeKeydown();
      stopQrTimer();
      if (sidebarNavHost && typeof sidebarNavHost.removeEventListener === 'function') {
        sidebarNavHost.removeEventListener('click', onSidebarNavClick);
        sidebarNavHost.removeEventListener('input', onSidebarNavInput);
      }
      syncWindowChrome(false);
    };

    function syncWindowChrome(active) {
      if (typeof document === 'undefined' || !document.getElementById) return;
      const pageEl = document.getElementById('bloraAgentPage');
      if (pageEl) {
        if (active) pageEl.setAttribute('data-settings-open', 'true');
        else pageEl.removeAttribute('data-settings-open');
      }
      const sidebar = document.getElementById('baHistory');
      if (sidebar && active) {
        if (sidebar.classList) sidebar.classList.add('bui-glass');
        if (typeof window !== 'undefined' && window.BloraUIGlass && typeof window.BloraUIGlass.scheduleScan === 'function') {
          window.BloraUIGlass.scheduleScan(document);
        }
      }
    }
    root.addEventListener('blora-close', event => {
      if (event.target === root) cleanup();
    });
    modal.promise.then(cleanup, cleanup);

    return { render, state, switchSection };
  }

  let currentModal = null;
  let currentController = null;
  let openingPromise = null;

  function ensureSettingsPage() {
    if (typeof document === 'undefined') return null;
    let page = typeof document.getElementById === 'function' ? document.getElementById('baSettingsPage') : null;
    if (!page && typeof document.createElement === 'function') {
      page = document.createElement('section');
      page.id = 'baSettingsPage';
      page.className = 'ba-settings-page';
      page.hidden = true;
      page.setAttribute('aria-label', '设置');
      page.innerHTML = '<div class="ba-settings-shell" data-settings-root>'
        + '<div class="ba-settings-topbar">'
        + '<button type="button" class="blora-button ba-settings-back bui-glass-capsule" data-variant="ghost" data-size="sm" data-action="close"><span data-fluent-icon="chevron-left-16-regular" data-fluent-size="16" aria-hidden="true"></span><span>返回对话</span></button>'
        + '<span class="ba-settings-topbar__title">设置</span>'
        + '</div>'
        + '<nav class="ba-settings-mobile-nav" aria-label="设置分类" data-settings-mobile-nav></nav>'
        + '<div class="ba-settings-main"><div class="ba-settings-body" data-settings-body></div></div>'
        + '</div>';
    }
    if (!page) return null;
    const host = (typeof document.querySelector === 'function' && document.querySelector('.ba-main'))
      || (typeof document.getElementById === 'function' && document.getElementById('bloraAgentPage'))
      || document.body
      || null;
    if (host && typeof host.appendChild === 'function' && page.parentNode !== host) {
      host.appendChild(page);
    }
    return page;
  }

  async function open(arg) {
    const section = normalizeOpenArg(arg);
    if (typeof window === 'undefined') return null;
    if (currentModal) {
      if (currentController) currentController.switchSection(section);
      return currentModal;
    }
    if (openingPromise) return openingPromise;
    openingPromise = (async () => {
      const page = ensureSettingsPage();
      if (!page) return null;
      page.hidden = false;
      let resolvePromise;
      const promise = new Promise(resolve => { resolvePromise = resolve; });
      let settled = false;
      const modal = {
        element: page,
        promise,
        close(value) {
          if (settled) return;
          settled = true;
          page.hidden = true;
          if (currentModal === modal) currentModal = null;
          currentController = null;
          resolvePromise(value === undefined ? false : value);
          const pageApi = window.BloraAgentPage;
          if (pageApi && typeof pageApi.renderSidebar === 'function') {
            try { pageApi.renderSidebar(); } catch (_) { /* ignore */ }
          }
        },
      };
      currentModal = modal;
      const controller = createController(modal, section);
      currentController = controller;
      modal.promise.then(() => {
        if (currentModal === modal) currentModal = null;
      });
      const agentPage = typeof document !== 'undefined' && document.getElementById
        ? document.getElementById('bloraAgentPage') : null;
      if (agentPage) agentPage.setAttribute('data-settings-open', 'true');
      try {
        if (window.innerWidth <= 800 && window.BloraAgentPage && typeof window.BloraAgentPage.toggleHistory === 'function') {
          window.BloraAgentPage.toggleHistory(false);
        }
      } catch (_) { /* ignore */ }
      return modal;
    })();
    try {
      return await openingPromise;
    } finally {
      openingPromise = null;
    }
  }

  function close() {
    if (currentModal) {
      try { currentModal.close(); } catch (_) { /* ignore */ }
      currentModal = null;
    }
  }


    function maybeNotifyAvailableUpdate() {
      if (typeof window === 'undefined' || typeof fetch !== 'function') return;
      try {
        const key = 'blora-update-notified';
        if (window.sessionStorage && sessionStorage.getItem(key)) return;
      } catch (_) {}
      fetch('/api/update/status', { credentials: 'same-origin' }).then(r => r.ok ? r.json() : null).then(st => {
        if (!st || !st.runtime) return;
        const ver = st.runtime.staged_version || st.runtime.available_version;
        if (!ver) return;
        try { if (window.sessionStorage) sessionStorage.setItem('blora-update-notified', ver); } catch (_) {}
        const msg = st.runtime.staged_version
          ? ('Blora 新版本 ' + ver + ' 已下载，将在空闲时自动生效（设置 → 更新）')
          : ('Blora 发现新版本 ' + ver + '（设置 → 更新）');
        if (window.app && typeof window.app.showToast === 'function') {
          window.app.showToast(msg, 'info');
        } else if (typeof document !== 'undefined') {
          const stack = document.getElementById('toast-stack');
          if (stack) {
            const node = document.createElement('div');
            node.className = 'app-toast app-toast--info';
            node.textContent = msg;
            stack.appendChild(node);
            setTimeout(() => node.remove(), 4800);
          }
        }
      }).catch(() => {});
    }
    if (typeof setTimeout === 'function') setTimeout(maybeNotifyAvailableUpdate, 4000);

  if (typeof window !== 'undefined') {
    window.BloraSettings = {
      open,
      close,
      isOpen: () => Boolean(currentModal),
      renderNav,
      switchSection: (section) => {
        if (currentController) currentController.switchSection(section);
      },
    };
    window.BloraChannels = { open: () => open('channels') };

    if (typeof document !== 'undefined' && !window.__baSettingsBound) {
      window.__baSettingsBound = true;
      document.addEventListener('click', event => {
        const target = event.target;
        if (!target || !target.closest) return;
        const channelsBtn = target.closest('[data-open-channels]');
        if (channelsBtn) {
          event.preventDefault();
          open('channels');
          return;
        }
        const settingsBtn = target.closest('#baSettingsBtn, [data-open-settings]');
        if (settingsBtn) {
          event.preventDefault();
          open('channels');
        }
      });
    }
  }

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = {
      open,
      close,
      STAR_SEQUENCE,
      PLATFORMS,
      escapeHtml,
      starChar,
      stateBadge,
      planStatusPatch,
      permissionStatusMeta,
      renderPermissionBadge,
      permissionSummaryText,
      renderPermissionList,
      cardPermissionSummaryHtml,
      cardPermissionPanelHtml,
      cleanSvg,
      parseListText,
      uniqueChannelId,
      emptyForm,
      formFromStatus,
      validateFormClient,
      buildChannelPayload,
      normalizeOpenArg,
      renderBody,
      renderNav,
      renderAddPickerHtml,
      renderListHtml,
      renderFormHtml,
      renderQrHtml,
      renderPairingHtml,
      renderGroupAuthHtml,
      renderNewSessionHtml,
      renderUpdatesHtml,
    };
  }
})();
