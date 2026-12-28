// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Group 群聊独立页面：监控时间线/唤醒日志与配置群模式、主动发言、判定模型与保留策略。
//! 仅在 QQ 渠道在线时显示入口。

(function () {
  'use strict';

  const GROUP_MODE_LABELS = {
    mention: '仅 @ 模式',
    observe: '观察模式',
    proactive: '主动模式',
  };

  function modeLabel(mode) {
    return GROUP_MODE_LABELS[mode] || GROUP_MODE_LABELS.mention;
  }

  function isQqOnline(status) {
    return !!(status && status.online === true);
  }

  function parseList(text) {
    return String(text || '')
      .split(/[\n,，]+/)
      .map(item => item.trim())
      .filter(Boolean);
  }

  function parseOptionalInt(value) {
    const text = String(value == null ? '' : value).trim();
    if (!text) return null;
    const n = Number(text);
    return Number.isFinite(n) ? Math.trunc(n) : null;
  }

  function buildSettingsPatch(form) {
    const patch = {};
    if (form.groupMode !== undefined) patch.groupMode = form.groupMode;
    if (form.proactiveMinIntervalSecs !== undefined) patch.proactiveMinIntervalSecs = form.proactiveMinIntervalSecs;
    if (form.proactiveMaxPerHour !== undefined) patch.proactiveMaxPerHour = form.proactiveMaxPerHour;
    if (form.quietHours !== undefined) patch.quietHours = form.quietHours;
    if (form.wakeKeywords !== undefined) patch.wakeKeywords = form.wakeKeywords;
    if (form.wakeAliases !== undefined) patch.wakeAliases = form.wakeAliases;
    if (form.allowAtAll !== undefined) patch.allowAtAll = !!form.allowAtAll;
    if (form.wakeSampleProbability !== undefined) patch.wakeSampleProbability = form.wakeSampleProbability;
    if (form.wakeClassifierProvider !== undefined) patch.wakeClassifierProvider = form.wakeClassifierProvider;
    if (form.wakeClassifierModel !== undefined) patch.wakeClassifierModel = form.wakeClassifierModel;
    if (form.patrolIntervalSecs !== undefined) patch.patrolIntervalSecs = form.patrolIntervalSecs;
    return patch;
  }

  function formatTimelineMeta(message) {
    const bits = [];
    if (message.mentionedBot) bits.push('@机器人');
    if (message.consumedAt) bits.push('已消费');
    else bits.push('未读');
    if (message.replyToMessageId) bits.push('引用 ' + message.replyToMessageId);
    if (message.messageId) bits.push(message.messageId);
    return bits.join(' · ');
  }

  function groupPermissionsFor(status, channelId, groupId) {
    const channels = (status && status.channels) || [];
    const channel = channels.find(item => item && item.id === channelId);
    const map = (channel && channel.groupPermissions) || {};
    const perms = map[groupId];
    return Array.isArray(perms) ? perms : [];
  }

  function groupPermissionStatusMeta(status) {
    switch (String(status || '').toLowerCase()) {
      case 'available': return { label: '可用', tone: 'ok' };
      case 'unavailable': return { label: '不可用', tone: 'danger' };
      case 'unknown': return { label: '未检测', tone: 'busy' };
      case 'disabled': return { label: '已关闭', tone: 'muted' };
      default: return { label: '未检测', tone: 'muted' };
    }
  }

  function renderGroupPermissionsHtml(perms) {
    if (!Array.isArray(perms) || !perms.length) {
      return '<p class="ba-group-empty">尚未同步群内权限；QQ 渠道在线后会自动同步，或重启渠道重新探测。</p>';
    }
    return '<div class="ba-group-perm-list">' + perms.map(perm => {
      const p = perm || {};
      const meta = groupPermissionStatusMeta(p.status);
      const detail = p.detail ? '<div class="ba-group-perm-detail">' + escapeHtml(p.detail) + '</div>' : '';
      return '<div class="ba-group-perm-row" data-group-permission-id="' + escapeHtml(p.id || '') + '">'
        + '<span class="ba-settings-badge ba-group-perm-badge" data-tone="' + meta.tone + '">' + escapeHtml(meta.label) + '</span>'
        + '<div><strong>' + escapeHtml(p.label || p.id || '') + '</strong>'
        + (p.code ? ' <code>' + escapeHtml(p.code) + '</code>' : '')
        + detail + '</div>'
        + '</div>';
    }).join('') + '</div>';
  }

  const exported = {
    modeLabel,
    isQqOnline,
    parseList,
    parseOptionalInt,
    buildSettingsPatch,
    formatTimelineMeta,
    groupPermissionsFor,
    groupPermissionStatusMeta,
    renderGroupPermissionsHtml,
  };

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = exported;
  }
  if (typeof window === 'undefined' || typeof document === 'undefined') {
    return;
  }

  function escapeHtml(value) {
    return String(value == null ? '' : value)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function renderMarkdown(text) {
    const raw = String(text || '');
    try {
      if (window.marked && typeof window.marked.parse === 'function') {
        return window.marked.parse(raw);
      }
    } catch (_) {}
    return escapeHtml(raw).replace(/\n/g, '<br>');
  }

  async function csrfHeaders(extra = {}) {
    try {
      if (window.BloraAgentPage && typeof window.BloraAgentPage.csrfHeaders === 'function') {
        return await window.BloraAgentPage.csrfHeaders(extra);
      }
    } catch (_) {}
    return extra;
  }

  async function requestJson(path, options = {}) {
    const headers = await csrfHeaders(options.body ? { 'Content-Type': 'application/json' } : {});
    const response = await fetch(path, { credentials: 'same-origin', ...options, headers: { ...headers, ...(options.headers || {}) } });
    const data = await response.json().catch(() => ({}));
    if (!response.ok) {
      throw new Error(data.error || `HTTP ${response.status}`);
    }
    return data;
  }

  const state = {
    open: false,
    previousMode: null,
    qqStatus: null,
    groups: null,
    selectedKey: null,
    timeline: [],
    logs: [],
    message: '',
    messageTone: 'info',
    loading: false,
    timer: null,
  };

  function groupKey(group) {
    return `${group.channelId}::${group.groupId}`;
  }

  function allGroups() {
    const snap = state.groups || {};
    return [...(snap.approved || []), ...(snap.pending || [])];
  }

  function selectedGroup() {
    const list = allGroups();
    return list.find(g => groupKey(g) === state.selectedKey) || null;
  }

  function ensurePage() {
    if (document.getElementById('baGroupPage')) return;
    const page = document.createElement('section');
    page.id = 'baGroupPage';
    page.className = 'ba-group-page';
    page.hidden = true;
    page.setAttribute('aria-label', 'Group 群聊');
    page.innerHTML = '<div class="ba-group-shell" data-group-root></div>';
    const host = document.querySelector('.ba-main') || document.getElementById('bloraAgentPage') || document.body;
    host.appendChild(page);
    page.addEventListener('click', onPageClick);
    page.addEventListener('change', onPageChange);
  }

  function ensureEntry() {
    const sidebar = document.getElementById('baHistory');
    if (!sidebar) return;
    if (!document.getElementById('baGroupNavBtn')) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.id = 'baGroupNavBtn';
      btn.className = 'ba-group-nav';
      btn.textContent = 'Group 群聊';
      btn.hidden = true;
      btn.addEventListener('click', () => open());
      const filter = sidebar.querySelector('.ba-history__filter');
      const list = document.getElementById('baHistoryList');
      if (filter && filter.parentNode === sidebar) {
        filter.insertAdjacentElement('afterend', btn);
      } else if (list) {
        list.insertAdjacentElement('beforebegin', btn);
      } else {
        sidebar.appendChild(btn);
      }
    }
    ensureModeOption();
  }

  function ensureModeOption() {
    const select = document.getElementById('baAgentMode');
    if (!select) return;
    let option = select.querySelector('blora-option[value="group"]');
    if (!option) {
      option = document.createElement('blora-option');
      option.setAttribute('value', 'group');
      option.textContent = 'Group 群聊';
      select.appendChild(option);
    }
    option.hidden = !isQqOnline(state.qqStatus);
  }

  function patchAgentMode() {
    const page = window.BloraAgentPage;
    if (!page || page._groupModePatched) return;
    const original = page.selectAgentMode;
    if (typeof original !== 'function') return;
    page.selectAgentMode = async function (mode) {
      if (mode === 'group') {
        await open();
        return;
      }
      if (state.open) close(false);
      const result = await original.call(page, mode);
      if (typeof page.loadHistory === 'function') await page.loadHistory();
      notifySidebar();
      return result;
    };
    page._groupModePatched = true;
  }

  function setEntryVisibility(online) {
    const btn = document.getElementById('baGroupNavBtn');
    if (btn) btn.hidden = !online;
    ensureModeOption();
    if (!online && state.open) {
      render();
    }
  }

  async function refreshStatus() {
    try {
      state.qqStatus = await requestJson('/api/channels/qq/status');
    } catch (_) {
      state.qqStatus = { online: false, channels: [] };
    }
    setEntryVisibility(isQqOnline(state.qqStatus));
    notifySidebar();
    return state.qqStatus;
  }

  async function refreshGroups() {
    state.groups = await requestJson('/api/channels/groups');
    const list = allGroups();
    if (!state.selectedKey || !list.some(g => groupKey(g) === state.selectedKey)) {
      const firstApproved = (state.groups.approved || [])[0] || list[0];
      state.selectedKey = firstApproved ? groupKey(firstApproved) : null;
    }
    notifySidebar();
  }

  async function loadSelectedData() {
    const group = selectedGroup();
    if (!group) {
      state.timeline = [];
      state.logs = [];
      return;
    }
    const base = `channelId=${encodeURIComponent(group.channelId)}&groupId=${encodeURIComponent(group.groupId)}`;
    const [timeline, logs] = await Promise.all([
      requestJson(`/api/channels/groups/timeline?${base}&limit=100`),
      requestJson(`/api/channels/groups/wake-logs?${base}&limit=80`),
    ]);
    state.timeline = Array.isArray(timeline.messages) ? timeline.messages : [];
    state.logs = Array.isArray(logs.logs) ? logs.logs : [];
  }

  async function refreshAll() {
    state.loading = true;
    render();
    try {
      await refreshStatus();
      await refreshGroups();
      await loadSelectedData();
      state.message = '';
    } catch (error) {
      state.message = error.message || String(error);
      state.messageTone = 'error';
    } finally {
      state.loading = false;
      render();
    }
  }

  async function open() {
    ensurePage();
    ensureEntry();
    patchAgentMode();
    state.open = true;
    const page = window.BloraAgentPage;
    if (page) {
      if (page.agentMode !== 'group') {
        state.previousMode = ['code', 'work', 'agent'].includes(page.agentMode) ? page.agentMode : 'code';
        page.agentMode = 'group';
        try { localStorage.setItem('baAgentMode', 'group'); } catch (_) {}
        if (typeof page.renderAgentMode === 'function') page.renderAgentMode();
      }
      if (typeof page.renderSidebar === 'function') page.renderSidebar();
      if (typeof page.loadHistory === 'function') page.loadHistory();
    }
    const pageEl = document.getElementById('baGroupPage');
    if (pageEl) pageEl.hidden = false;
    notifySidebar();
    await refreshAll();
    if (!state.timer) {
      state.timer = setInterval(() => {
        if (!state.open) return;
        refreshStatus().then(() => {
          if (state.open && document.getElementById('baGroupPage') && !document.getElementById('baGroupPage').hidden) {
            render();
          }
        });
      }, 10000);
    }
  }

  function close(restore = true) {
    const wasOpen = state.open;
    state.open = false;
    const pageEl = document.getElementById('baGroupPage');
    if (pageEl) pageEl.hidden = true;
    const page = window.BloraAgentPage;
    if (restore && page && page.agentMode === 'group') {
      const next = ['code', 'work', 'agent'].includes(state.previousMode) ? state.previousMode : 'code';
      page.agentMode = next;
      try { localStorage.setItem('baAgentMode', next); } catch (_) {}
      if (typeof page.renderAgentMode === 'function') page.renderAgentMode();
      if (typeof page.loadHistory === 'function') page.loadHistory();
      else if (typeof page.renderSidebar === 'function') page.renderSidebar();
    }
    if (wasOpen) notifySidebar();
  }

  function notifySidebar() {
    if (typeof window === 'undefined') return;
    try {
      if (typeof window.dispatchEvent === 'function') {
        const event = typeof CustomEvent === 'function'
          ? new CustomEvent('ba:group-changed')
          : { type: 'ba:group-changed' };
        window.dispatchEvent(event);
        return;
      }
    } catch (_) {}
    const page = window.BloraAgentPage;
    if (page && typeof page.renderSidebar === 'function' && !(window.BloraSettings && typeof window.BloraSettings.isOpen === 'function' && window.BloraSettings.isOpen())) {
      page.renderSidebar();
    }
  }

  function snapshot() {
    return {
      open: state.open,
      online: isQqOnline(state.qqStatus),
      groups: state.groups || { approved: [], pending: [] },
      selectedKey: state.selectedKey,
    };
  }

  async function selectGroup(channelId, groupId) {
    const key = `${channelId}::${groupId}`;
    if (state.selectedKey !== key) {
      state.selectedKey = key;
      state.message = '';
      state.loading = true;
      render();
      try {
        await loadSelectedData();
      } catch (error) {
        state.message = error.message || String(error);
        state.messageTone = 'error';
      } finally {
        state.loading = false;
        render();
      }
    }
    notifySidebar();
  }

  function channelOf(group) {
    const list = (state.qqStatus && state.qqStatus.channels) || [];
    return list.find(c => c.id === group.channelId) || null;
  }

  function render() {
    const root = document.querySelector('[data-group-root]');
    if (!root) return;
    const online = isQqOnline(state.qqStatus);
    const groups = allGroups();
    const group = selectedGroup();
    const diagnostics = (state.qqStatus && state.qqStatus.diagnostics) || {};
    const messageHtml = state.message
      ? `<div class="ba-group-message" data-tone="${escapeHtml(state.messageTone)}">${escapeHtml(state.message)}</div>`
      : '';

    if (!online) {
      root.innerHTML = `
        <header class="ba-group-head">
          <div>
            <h2>Group 群聊</h2>
            <p class="ba-group-sub">仅当 QQ 渠道在线时可用。</p>
          </div>
          <div class="ba-group-head__actions">
            <button type="button" class="blora-button" data-variant="outline" data-group-action="refresh">刷新</button>
            <button type="button" class="blora-button" data-variant="ghost" data-group-action="close">关闭</button>
          </div>
        </header>
        ${messageHtml}
        <div class="ba-group-offline">
          <strong>QQ 渠道当前未在线</strong>
          <p>请先在「设置 → IM 渠道」中连接 QQ 机器人并等待状态变为 online。</p>
          <button type="button" class="blora-button" data-variant="primary" data-group-action="open-channels">打开 IM 渠道设置</button>
        </div>`;
      return;
    }

    const groupListHtml = groups.length
      ? groups.map(item => {
          const key = groupKey(item);
          const active = key === state.selectedKey;
          const approved = item.status === 'approved';
          return `<button type="button" class="ba-group-item${active ? ' is-active' : ''}" data-group-action="select-group" data-group-key="${escapeHtml(key)}">
            <span class="ba-group-item__head">
              <strong>${escapeHtml(item.groupId)}</strong>
              <span class="ba-group-pill" data-status="${approved ? 'approved' : 'pending'}">${approved ? '已批准' : '待批准'}</span>
            </span>
            <span class="ba-group-item__meta">${escapeHtml(item.channelId)} · ${escapeHtml(modeLabel(item.groupMode))} · ${escapeHtml(item.memberScope === 'all' ? '所有人可用' : '仅私聊已授权成员')}</span>
            ${item.requesterName || item.requesterId ? `<span class="ba-group-item__meta">申请人：${escapeHtml(item.requesterName || item.requesterId)}</span>` : ''}
          </button>`;
        }).join('')
      : '<p class="ba-group-empty">暂无群聊记录。管理员可在 IM 渠道设置中批准群授权。</p>';

    let detailHtml = '<div class="ba-group-empty">请选择一个已批准的群查看时间线与配置。</div>';
    if (group) {
      const approved = group.status === 'approved';
      const channel = channelOf(group);
      const timelineHtml = state.timeline.length
        ? state.timeline.map(msg => {
            const name = (msg.senderName || '').trim() || msg.senderId || '未知成员';
            const time = msg.timestamp ? new Date(msg.timestamp).toLocaleString() : '';
            const meta = formatTimelineMeta(msg);
            return `<article class="ba-group-msg" data-consumed="${msg.consumedAt ? 'true' : 'false'}">
              <header>
                <strong>${escapeHtml(name)}</strong>
                <span>${escapeHtml(msg.senderId || '')}${msg.senderRole ? ' · ' + escapeHtml(msg.senderRole) : ''}</span>
                <time>${escapeHtml(time)}</time>
              </header>
              <div class="ba-group-msg__body">${renderMarkdown(msg.content)}</div>
              <footer>${escapeHtml(meta)}</footer>
            </article>`;
          }).join('')
        : '<p class="ba-group-empty">该群暂无可展示的时间线消息。observe/proactive 模式会记录新消息。</p>';

      const logsHtml = state.logs.length
        ? state.logs.map(log => `<tr>
            <td>${escapeHtml(log.timestamp ? new Date(log.timestamp).toLocaleString() : '')}</td>
            <td>${escapeHtml(log.trigger || '')}</td>
            <td><span class="ba-group-decision" data-decision="${escapeHtml(log.decision || '')}">${escapeHtml(log.decision || '')}</span></td>
            <td>${escapeHtml(log.reason || '')}</td>
            <td>${escapeHtml(log.runId || '')}</td>
          </tr>`).join('')
        : '<tr><td colspan="5" class="ba-group-empty">暂无唤醒日志。</td></tr>';

      const settingsForm = approved ? `
        <form class="ba-group-form" data-group-settings-form>
          <div class="ba-group-grid">
            <label><span>群模式</span>
              <select name="groupMode" class="blora-input">
                ${['mention', 'observe', 'proactive'].map(mode => `<option value="${mode}"${group.groupMode === mode ? ' selected' : ''}>${modeLabel(mode)} (${mode})</option>`).join('')}
              </select>
            </label>
            <label><span>主动发言最小间隔（秒）</span><input name="proactiveMinIntervalSecs" type="number" min="5" class="blora-input" value="${escapeHtml(group.proactiveMinIntervalSecs)}"></label>
            <label><span>每小时最多主动发言（条）</span><input name="proactiveMaxPerHour" type="number" min="1" class="blora-input" value="${escapeHtml(group.proactiveMaxPerHour)}"></label>
            <label><span>免打扰时段（HH:MM-HH:MM，可留空）</span><input name="quietHours" class="blora-input" placeholder="23:00-08:00" value="${escapeHtml(group.quietHours || '')}"></label>
            <label><span>唤醒关键词（逗号/换行分隔）</span><textarea name="wakeKeywords" rows="2" class="blora-input">${escapeHtml((group.wakeKeywords || []).join(', '))}</textarea></label>
            <label><span>唤醒别名（逗号/换行分隔）</span><textarea name="wakeAliases" rows="2" class="blora-input">${escapeHtml((group.wakeAliases || []).join(', '))}</textarea></label>
            <label><span>判定模型供应商覆盖（留空继承渠道默认）</span><input name="wakeClassifierProvider" class="blora-input" value="${escapeHtml(group.wakeClassifierProvider || '')}"></label>
            <label><span>判定模型名称覆盖（留空继承渠道默认）</span><input name="wakeClassifierModel" class="blora-input" value="${escapeHtml(group.wakeClassifierModel || '')}"></label>
            <label><span>定时巡场间隔（秒，0 关闭）</span><input name="patrolIntervalSecs" type="number" min="0" class="blora-input" value="${escapeHtml(group.patrolIntervalSecs || 0)}"></label>
            <label><span>随机抽样唤醒概率（0~1，0 关闭）</span><input name="wakeSampleProbability" type="number" min="0" max="1" step="0.01" class="blora-input" value="${escapeHtml(group.wakeSampleProbability || 0)}"></label>
            <label class="ba-group-check"><input name="allowAtAll" type="checkbox"${group.allowAtAll ? ' checked' : ''}><span>允许 &lt;@all&gt; @全体成员</span></label>
          </div>
          <div class="ba-group-actions">
            <button type="submit" class="blora-button" data-variant="primary">保存群配置</button>
            <span class="ba-group-hint">群批准/成员范围请到「设置 → IM 渠道 → 群聊授权」管理。</span>
          </div>
        </form>` : '<p class="ba-group-empty">该群尚未批准，请先到 IM 渠道设置的群聊授权中批准。</p>';

      const channelSettings = channel ? `
        <section class="ba-group-card">
          <h3>渠道级默认设置（${escapeHtml(channel.id)}${channel.name ? ' · ' + escapeHtml(channel.name) : ''}）</h3>
          <form class="ba-group-form" data-group-channel-form>
            <div class="ba-group-grid">
              <label><span>群聊访问策略</span>
                <select name="groupPolicy" class="blora-input">
                  ${['disabled', 'mention', 'allowlist', 'open', 'pairing'].map(p => `<option value="${p}"${channel.groupPolicy === p ? ' selected' : ''}>${p}</option>`).join('')}
                </select>
              </label>
              <label><span>默认判定模型供应商</span><input name="wakeClassifierProvider" class="blora-input" value="${escapeHtml(channel.wakeClassifierProvider || '')}"></label>
              <label><span>默认判定模型名称</span><input name="wakeClassifierModel" class="blora-input" value="${escapeHtml(channel.wakeClassifierModel || '')}"></label>
              <label><span>时间线保留天数</span><input name="timelineRetentionDays" type="number" min="1" class="blora-input" value="${escapeHtml(channel.timelineRetentionDays || 7)}"></label>
              <label><span>每群最多保留消息数</span><input name="timelineMaxMessagesPerGroup" type="number" min="1" class="blora-input" value="${escapeHtml(channel.timelineMaxMessagesPerGroup || 2000)}"></label>
              <label><span>QQ Ark 模板 ID（可选）</span><input name="arkTemplateId" class="blora-input" value="${escapeHtml(channel.arkTemplateId || '')}"></label>
            </div>
            <div class="ba-group-actions">
              <button type="submit" class="blora-button" data-variant="outline">保存渠道默认设置</button>
              <span class="ba-group-hint">修改渠道设置会热重启该 QQ 渠道。</span>
            </div>
          </form>
        </section>` : '';

      const groupPerms = groupPermissionsFor(state.qqStatus, group.channelId, group.groupId);
      detailHtml = `
        <div class="ba-group-detail__head">
          <div>
            <h3>${escapeHtml(group.groupId)}</h3>
            <p class="ba-group-sub">渠道 ${escapeHtml(group.channelId)} · ${escapeHtml(modeLabel(group.groupMode))} · ${escapeHtml(group.memberScope === 'all' ? '所有人可用' : '仅私聊已授权成员')}</p>
          </div>
          <div class="ba-group-head__actions">
            <button type="button" class="blora-button" data-variant="outline" data-group-action="refresh-selected">刷新数据</button>
            <button type="button" class="blora-button" data-variant="danger" data-group-action="clear-timeline"${approved ? '' : ' disabled'}>清空时间线</button>
          </div>
        </div>
        ${group.status !== 'approved' ? '<div class="ba-group-message" data-tone="info">该群尚待管理员批准；批准与成员范围请在 IM 渠道设置的「群聊授权」中操作。</div>' : ''}
        <section class="ba-group-card">
          <h3>平台权限（群内）</h3>
          ${renderGroupPermissionsHtml(groupPerms)}
        </section>
        <section class="ba-group-card">
          <h3>群配置</h3>
          ${settingsForm}
        </section>
        <section class="ba-group-card">
          <h3>持久化时间线 <small>${state.timeline.length} 条</small></h3>
          <div class="ba-group-timeline">${timelineHtml}</div>
        </section>
        <section class="ba-group-card">
          <h3>唤醒日志 <small>${state.logs.length} 条</small></h3>
          <div class="ba-group-table-wrap"><table class="ba-group-table">
            <thead><tr><th>时间</th><th>触发</th><th>决定</th><th>原因</th><th>Run ID</th></tr></thead>
            <tbody>${logsHtml}</tbody>
          </table></div>
        </section>
        ${channelSettings}`;
    }

    root.innerHTML = `
      <header class="ba-group-head">
        <div>
          <h2>Group 群聊</h2>
          <p class="ba-group-sub">QQ 群聊实时感知、主动发言与持久化时间线${state.loading ? ' · 加载中…' : ''}</p>
        </div>
        <div class="ba-group-head__actions">
          <button type="button" class="blora-button" data-variant="outline" data-group-action="refresh">刷新</button>
          <button type="button" class="blora-button" data-variant="ghost" data-group-action="close">关闭</button>
        </div>
      </header>
      ${messageHtml}
      <div class="ba-group-hint ba-group-diagnostic">${escapeHtml(diagnostics.fullGroupMessageHint || '')}</div>
      <div class="ba-group-layout">
        <aside class="ba-group-list">
          <h3>群列表 <small>${groups.length}</small></h3>
          <div class="ba-group-list__items">${groupListHtml}</div>
          <button type="button" class="blora-button" data-variant="ghost" data-group-action="open-channels">管理群授权（IM 渠道设置）</button>
        </aside>
        <main class="ba-group-detail">${detailHtml}</main>
      </div>`;
  }

  async function saveGroupSettings(form) {
    const group = selectedGroup();
    if (!group) return;
    const data = new FormData(form);
    const patch = buildSettingsPatch({
      groupMode: String(data.get('groupMode') || 'mention'),
      proactiveMinIntervalSecs: parseOptionalInt(data.get('proactiveMinIntervalSecs')),
      proactiveMaxPerHour: parseOptionalInt(data.get('proactiveMaxPerHour')),
      quietHours: String(data.get('quietHours') || '').trim(),
      wakeKeywords: parseList(data.get('wakeKeywords')),
      wakeAliases: parseList(data.get('wakeAliases')),
      allowAtAll: form.querySelector('[name="allowAtAll"]')?.checked === true,
      wakeSampleProbability: Number(data.get('wakeSampleProbability') || 0),
      wakeClassifierProvider: String(data.get('wakeClassifierProvider') || '').trim(),
      wakeClassifierModel: String(data.get('wakeClassifierModel') || '').trim(),
      patrolIntervalSecs: parseOptionalInt(data.get('patrolIntervalSecs')),
    });
    await requestJson('/api/channels/groups/settings', {
      method: 'POST',
      body: JSON.stringify({ channelId: group.channelId, groupId: group.groupId, ...patch }),
    });
    state.message = '群配置已保存。';
    state.messageTone = 'success';
    await refreshAll();
  }

  async function saveChannelSettings(form) {
    const group = selectedGroup();
    if (!group) return;
    const data = new FormData(form);
    const payload = {
      channelId: group.channelId,
      groupPolicy: String(data.get('groupPolicy') || '').trim(),
      wakeClassifierProvider: String(data.get('wakeClassifierProvider') || '').trim(),
      wakeClassifierModel: String(data.get('wakeClassifierModel') || '').trim(),
      timelineRetentionDays: parseOptionalInt(data.get('timelineRetentionDays')),
      timelineMaxMessagesPerGroup: parseOptionalInt(data.get('timelineMaxMessagesPerGroup')),
      arkTemplateId: String(data.get('arkTemplateId') || '').trim(),
    };
    await requestJson('/api/channels/groups/channel-settings', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
    state.message = '渠道默认设置已保存，QQ 渠道将热重启。';
    state.messageTone = 'success';
    await refreshAll();
  }

  async function onPageClick(event) {
    const target = event.target.closest('[data-group-action]');
    if (!target) return;
    const action = target.getAttribute('data-group-action');
    if (action === 'close') {
      close();
      return;
    }
    if (action === 'open-channels') {
      if (window.BloraChannels && typeof window.BloraChannels.open === 'function') {
        window.BloraChannels.open();
      }
      return;
    }
    if (action === 'select-group') {
      const channelId = target.getAttribute('data-channel-id') || '';
      const groupId = target.getAttribute('data-group-id') || '';
      const key = target.getAttribute('data-group-key') || '';
      if (channelId && groupId) {
        await selectGroup(channelId, groupId);
      } else {
        state.selectedKey = key || null;
        state.message = '';
        state.loading = true;
        render();
        try {
          await loadSelectedData();
        } catch (error) {
          state.message = error.message || String(error);
          state.messageTone = 'error';
        } finally {
          state.loading = false;
          render();
        }
      }
      return;
    }
    if (action === 'refresh' || action === 'refresh-selected') {
      await refreshAll();
      return;
    }
    if (action === 'clear-timeline') {
      const group = selectedGroup();
      if (!group) return;
      if (!window.confirm(`确认清空群 ${group.groupId} 的持久化时间线？此操作不可恢复。`)) return;
      try {
        await requestJson('/api/channels/groups/timeline/clear', {
          method: 'POST',
          body: JSON.stringify({ channelId: group.channelId, groupId: group.groupId }),
        });
        state.message = '时间线已清空。';
        state.messageTone = 'success';
        await refreshAll();
      } catch (error) {
        state.message = error.message || String(error);
        state.messageTone = 'error';
        render();
      }
    }
  }

  async function onPageChange(event) {
    if (event.target && event.target.matches('[data-group-settings-form] [name="groupMode"]')) {
      // Mode change still requires save; nothing to do here.
    }
  }

  document.addEventListener('submit', async (event) => {
    const form = event.target;
    if (!(form instanceof HTMLFormElement)) return;
    if (form.matches('[data-group-settings-form]')) {
      event.preventDefault();
      try {
        await saveGroupSettings(form);
      } catch (error) {
        state.message = error.message || String(error);
        state.messageTone = 'error';
        render();
      }
    } else if (form.matches('[data-group-channel-form]')) {
      event.preventDefault();
      try {
        await saveChannelSettings(form);
      } catch (error) {
        state.message = error.message || String(error);
        state.messageTone = 'error';
        render();
      }
    }
  });

  async function boot() {
    ensureEntry();
    patchAgentMode();
    await refreshStatus();
    ensureEntry();
  }

  window.BloraGroup = {
    open,
    close,
    selectGroup,
    snapshot,
    modeLabel,
    isOpen: () => state.open,
    refreshVisibility: refreshStatus,
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot, { once: true });
  } else {
    boot();
  }
}());
