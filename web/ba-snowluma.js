// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

/*
 * SnowLuma 部署与图形化分步向导（嵌入 Web 设置中心）。
 * - 纯 HTML 渲染函数可直接在 Node 测试中调用。
 * - 所有加载/等待指示统一使用与 TUI 相同的 20 字符星动画序列。
 * - 向导七步：环境检测 → 安装选项与协议同意 → 连接模式与渠道配置 → 下载校验安装 →
 *   启动与就绪 → QQ/OneBot 接入引导 → 完成汇总。
 */
(function () {
  'use strict';

  const STAR_SEQUENCE = [
    '✦', '✧', '✩', '✪', '✫', '✬', '✭', '✮', '✯', '✰',
    '✴', '✵', '✶', '✷', '✸', '✹', '✺', '✻', '✼', '✽',
  ];

  const CONNECTION_MODES = [
    { value: 'websocket', label: '正向 WebSocket（推荐）· 连接 SnowLuma wsServers' },
    { value: 'websocket-reverse', label: '反向 WebSocket · SnowLuma wsClients 连接 Blora' },
    { value: 'http-sse', label: 'HTTP + SSE · HTTP 调用动作，SSE 接收事件' },
    { value: 'http-webhook', label: 'HTTP + 事件上报 · HTTP 调用动作，POST 回调上报事件' },
  ];

  const WIZARD_STEPS = [
    { id: 1, key: 'env', title: '环境检测' },
    { id: 2, key: 'options', title: '安装选项' },
    { id: 3, key: 'config', title: '连接配置' },
    { id: 4, key: 'download', title: '下载安装' },
    { id: 5, key: 'start', title: '启动就绪' },
    { id: 6, key: 'qq', title: 'QQ 接入' },
    { id: 7, key: 'done', title: '完成' },
  ];

  const DM_OPTIONS = [
    { value: 'pairing', label: 'pairing · 陌生人需配对码审批（推荐）' },
    { value: 'allowlist', label: 'allowlist · 仅白名单用户可用' },
    { value: 'open', label: 'open · 开放私聊（需允许所有用户）' },
    { value: 'disabled', label: 'disabled · 关闭私聊' },
  ];

  const GROUP_OPTIONS = [
    { value: 'disabled', label: 'disabled · 默认不在群内响应' },
    { value: 'mention', label: 'mention · 群成员 @ 机器人即可对话' },
    { value: 'allowlist', label: 'allowlist · 白名单成员可用' },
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

  function optionsHtml(list, selected) {
    return list
      .map(o => '<option value="' + escapeHtml(o.value) + '"' + (o.value === selected ? ' selected' : '') + '>' + escapeHtml(o.label) + '</option>')
      .join('');
  }

  function initialForm() {
    return {
      version: '',
      flavor: 'full',
      method: 'native',
      dockerImage: 'motricseven7/snowluma',
      mode: 'websocket',
      token: '',
      channelId: 'snowluma-main',
      channelName: '',
      workspace: '',
      permissionMode: 'auto',
      dmPolicy: 'pairing',
      groupPolicy: 'mention',
      allowAllUsers: false,
      webhookBaseUrl: '',
      webuiPort: 5099,
      httpPort: 3000,
      wsPort: 3001,
      webuiPassword: '',
      configPolicy: 'overwrite',
      autoStart: true,
      statusCommandEnabled: true,
      enableChannel: true,
      acceptEula: false,
      acceptPrivacy: false,
      localPackage: '',
      mirror: '',
      githubRepo: '',
    };
  }

  function formFromStatus(status, base) {
    const form = Object.assign(initialForm(), base || {});
    const s = status || {};
    if (s.mode) form.mode = s.mode;
    if (s.flavor) form.flavor = s.flavor;
    if (s.method) form.method = s.method;
    if (s.webuiPort) form.webuiPort = Number(s.webuiPort) || 5099;
    if (s.httpPort) form.httpPort = Number(s.httpPort) || 3000;
    if (s.wsPort) form.wsPort = Number(s.wsPort) || 3001;
    if (s.channelId) form.channelId = s.channelId;
    if (typeof s.statusCommandEnabled === 'boolean') {
      form.statusCommandEnabled = s.statusCommandEnabled;
    }
    return form;
  }

  function buildInstallPayload(form) {
    const f = form || initialForm();
    const body = {
      version: String(f.version || '').trim() || null,
      flavor: f.flavor === 'lite' ? 'lite' : 'full',
      method: f.method === 'docker' ? 'docker' : 'native',
      dockerImage: String(f.dockerImage || '').trim() || 'motricseven7/snowluma',
      mode: f.mode || 'websocket',
      token: String(f.token || '').trim() || null,
      channelId: String(f.channelId || 'snowluma-main').trim(),
      channelName: String(f.channelName || '').trim() || null,
      workspace: String(f.workspace || '').trim() || null,
      permissionMode: f.permissionMode || 'auto',
      dmPolicy: f.dmPolicy || 'pairing',
      groupPolicy: f.groupPolicy || 'mention',
      allowAllUsers: Boolean(f.allowAllUsers),
      webhookBaseUrl: String(f.webhookBaseUrl || '').trim() || null,
      webuiPort: Number(f.webuiPort) || 5099,
      httpPort: Number(f.httpPort) || 3000,
      wsPort: Number(f.wsPort) || 3001,
      webuiPassword: String(f.webuiPassword || '').trim() || null,
      configPolicy: f.configPolicy || 'overwrite',
      autoStart: Boolean(f.autoStart),
      statusCommandEnabled: f.statusCommandEnabled !== false,
      enableChannel: Boolean(f.enableChannel),
      acceptEula: Boolean(f.acceptEula),
      acceptPrivacy: Boolean(f.acceptPrivacy),
      localPackage: String(f.localPackage || '').trim() || null,
      mirror: String(f.mirror || '').trim() || null,
      githubRepo: String(f.githubRepo || '').trim() || null,
    };
    return body;
  }

  function validateWizardStep(step, form) {
    const f = form || initialForm();
    if (step === 2) {
      if (!f.acceptEula || !f.acceptPrivacy) {
        return '请阅读并勾选同意 SnowLuma 的《最终用户许可协议》(EULA) 与《隐私政策》（SnowLuma 为非商业许可第三方项目）。';
      }
      const method = f.method === 'docker' ? 'docker' : 'native';
      if (method === 'native' && !f.localPackage) {
        const os = (f.os || '') + '/' + (f.arch || '');
        if (f.knownUnsupported) {
          return '当前平台（' + os + '）暂不支持原生发行包部署，请选择「Docker 部署」或改用离线安装包。';
        }
      }
    }
    if (step === 3) {
      if (!/^[A-Za-z0-9_-]{1,64}$/.test(String(f.channelId || '').trim())) {
        return '渠道 ID 只能包含字母、数字、-、_（1~64 位）。';
      }
      if (String(f.token || '').trim() && String(f.token || '').trim().length < 16) {
        return 'accessToken 长度至少 16 个字符（留空则自动生成高强度随机令牌）。';
      }
      if ((f.dmPolicy === 'open' || f.groupPolicy === 'open') && !f.allowAllUsers) {
        return '访问策略选择 open 时，必须同时勾选「允许所有用户」。';
      }
      const mode = f.mode || 'websocket';
      if (mode === 'http-sse' || mode === 'http-webhook' || mode === 'websocket-reverse') {
        const port = Number(f.httpPort) || 3000;
        if (port < 1 || port > 65535) return 'HTTP 端口必须在 1~65535 之间。';
      }
    }
    return null;
  }

  function callbackHint(form, daemonBase) {
    const f = form || {};
    const base = String(f.webhookBaseUrl || daemonBase || 'http://127.0.0.1:<daemon端口>').replace(/\/+$/, '');
    const id = String(f.channelId || 'snowluma-main');
    const url = base + '/webhooks/snowluma/' + id + '/<回调令牌>';
    if (f.mode === 'websocket-reverse') {
      return '反向 WebSocket：Blora 监听上述路径的 WS 升级；部署时会写入含令牌的完整地址到 SnowLuma wsClients。\n路径：' + url.replace(/^http/, 'ws');
    }
    if (f.mode === 'http-webhook') {
      return 'HTTP 上报：SnowLuma httpClients 会向该地址 POST 事件并带 HMAC-SHA1 签名（X-Signature）。部署时会写入完整配置。\n' + url;
    }
    if (f.mode === 'http-sse') {
      return 'HTTP SSE：Blora 调用 ' + 'http://127.0.0.1:' + (f.httpPort || 3000) + '/<action> 发送动作，并订阅 http://127.0.0.1:' + (f.httpPort || 3000) + '/_events 接收事件（自动支持重放游标）。';
    }
    return '正向 WebSocket：Blora 主动连接 ws://127.0.0.1:' + (f.wsPort || 3001) + '/（SnowLuma wsServers）。';
  }

  function renderStepper(current) {
    return '<ol class="ba-sl-stepper">' + WIZARD_STEPS.map(s => {
      const active = s.id === current;
      const done = s.id < current;
      return '<li class="ba-sl-step" data-active="' + (active ? 'true' : 'false') + '" data-done="' + (done ? 'true' : 'false') + '">'
        + '<span class="ba-sl-step__num">' + (done ? '✓' : String(s.id)) + '</span><span>' + escapeHtml(s.title) + '</span></li>';
    }).join('') + '</ol>';
  }

  function renderNotice(state) {
    if (!state || !state.notice || !state.notice.text) return '';
    const tone = state.notice.tone || 'info';
    return '<div class="ba-settings-notice" data-tone="' + escapeHtml(tone) + '" role="status">'
      + (tone === 'busy' ? starHtml() + ' ' : '') + escapeHtml(state.notice.text) + '</div>';
  }

  function badge(text, tone, busy) {
    return '<span class="ba-settings-badge" data-tone="' + escapeHtml(tone || 'muted') + '" data-busy="' + (busy ? 'true' : 'false') + '">'
      + (busy ? starHtml() : '') + escapeHtml(text) + '</span>';
  }

  function field(label, name, value, opts) {
    const o = opts || {};
    const type = o.type || 'text';
    const val = type === 'password' ? '' : ' value="' + escapeHtml(value) + '"';
    return '<label class="ba-settings-field">'
      + '<span class="ba-settings-label">' + escapeHtml(label) + '</span>'
      + '<div class="ba-settings-input-row">'
      + '<input class="blora-input" type="' + type + '" data-sl-field="' + escapeHtml(name) + '"' + val
      + ' placeholder="' + escapeHtml(o.placeholder || '') + '" spellcheck="false"'
      + (type === 'password' ? ' autocomplete="new-password"' : ' autocomplete="off"') + '>'
      + (type === 'password' ? '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-sl-action="toggle-secret" data-field="' + escapeHtml(name) + '">显示</button>' : '')
      + '</div>'
      + (o.hint ? '<span class="ba-settings-hint">' + escapeHtml(o.hint) + '</span>' : '')
      + '</label>';
  }

  function renderStatusSummary(state) {
    const s = (state && state.status) || {};
    const installed = Boolean(s.installed);
    const running = Boolean(s.running);
    return '<section class="ba-settings-card ba-settings-form-section" data-sl-summary>'
      + '<div class="ba-connect-card__head"><strong>运行状态</strong><div class="ba-settings-actions">'
      + (running
        ? badge('运行中', 'ok', false)
        : badge(installed ? '已停止' : '未安装', installed ? 'muted' : 'warn', false))
      + '</div></div>'
      + '<div class="ba-connect-detail__grid">'
      + '<span>版本</span><span>' + escapeHtml(s.version || '-') + (s.previousVersion ? '（上一版本 ' + escapeHtml(s.previousVersion) + '）' : '') + '</span>'
      + '<span>WebUI 地址</span><span>' + (s.webuiUrl ? '<code>' + escapeHtml(s.webuiUrl) + '</code>' : '-') + '</span>'
      + '<span>连接模式</span><span>' + escapeHtml(s.mode || '-') + '</span>'
      + '<span>关联渠道</span><span>' + escapeHtml(s.channelId || '-') + '</span>'
      + '<span>部署目录</span><span><code>' + escapeHtml(s.deployRoot || s.installDir || '-') + '</code></span>'
      + '</div></section>';
  }

  function isNoiseLogLine(line) {
    const noise = [
      '[Hook] account watch root failed:',
      '[Hook] account detection failed:',
      '[Hook] auto-load skip:',
      '[Hook] awaiting login:',
      '[Hook] pipe connected:',
      '[QQHook.Runtime] Client private-message reporting is available:',
      '[QQHook.Runtime] Client private-message reporting is unavailable:',
    ];
    if (noise.some((needle) => line.includes(needle))) return true;
    return line.includes('[Hook] load failed:') && line.includes('COMPONENT_LOAD_FAILED');
  }

  function visibleLogs(logs) {
    const out = [];
    for (const line of Array.isArray(logs) ? logs : []) {
      if (typeof line !== 'string' || isNoiseLogLine(line)) continue;
      if (out.length && out[out.length - 1] === line) continue;
      out.push(line);
    }
    return out;
  }

  function renderLogs(logs) {
    const lines = visibleLogs(logs);
    return '<section class="ba-settings-card ba-settings-form-section" data-sl-logs-card>'
      + '<div class="ba-connect-card__head"><strong>运行日志（最近 ' + lines.length + ' 行）</strong>'
      + '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-sl-action="refresh-logs">刷新日志</button></div>'
      + '<pre class="ba-sl-log-box">' + escapeHtml(lines.join('\n') || '（暂无日志输出）') + '</pre></section>';
  }

  function renderStepEnv(state) {
    const s = state.status || {};
    const p = s.platform || {};
    const node = s.node || {};
    const docker = s.docker || {};
    const ports = s.ports || {};
    const form = state.form || initialForm();
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>第 1 步 · 环境检测</strong></div>'
      + '<div class="ba-connect-detail__grid">'
      + '<span>操作系统 / 架构</span><span>' + escapeHtml((p.os || '?') + ' / ' + (p.arch || '?')) + '</span>'
      + '<span>原生发行包支持</span><span>' + (p.nativeSupported === false ? '不支持（请选 Docker 或离线包）' : '支持下载发行包') + '</span>'
      + '<span>系统 Node.js</span><span>' + (node.available ? escapeHtml('已安装 ' + node.version + '（Lite 版需 Node 24.22.1+ / 26.12.1+）') : '未检测到（完整版优先使用自带运行时或需安装 Node 24+）') + '</span>'
      + '<span>Docker</span><span>' + (docker.available ? '可用（可选择 Docker 部署）' : '未检测到 Docker') + '</span>'
      + '<span>当前已安装实例</span><span>' + (s.installed ? ('v' + escapeHtml(s.version || '?') + (s.running ? ' · 运行中' : ' · 已停止')) : '未安装') + '</span>'
      + '</div>'
      + '<div class="ba-settings-form-grid" style="margin-top:12px">'
      + field('WebUI 端口', 'webuiPort', form.webuiPort, { type: 'number', hint: (ports.webui ? '端口当前被占用，部署时会自动挑选空闲端口' : '默认 5099，仅绑定 127.0.0.1') })
      + field('OneBot HTTP 端口', 'httpPort', form.httpPort, { type: 'number', hint: (ports.http ? '端口当前被占用，将自动选择空闲端口' : 'http-sse / http-webhook 模式使用，默认 3000') })
      + field('OneBot WebSocket 端口', 'wsPort', form.wsPort, { type: 'number', hint: (ports.ws ? '端口当前被占用，将自动选择空闲端口' : 'websocket 模式使用，默认 3001') })
      + '</div>'
      + '<p class="ba-settings-hint">SnowLuma 会把 QQ 原生会话转换为 OneBot v11 服务。Blora 负责下载、校验、配置与托管 SnowLuma 进程，随后自动创建对应的 Blora IM 渠道。</p>'
      + '</section>';
  }

  function renderStepOptions(state) {
    const f = state.form || initialForm();
    const s = state.status || {};
    const nativeDisabled = s.platform && s.platform.nativeSupported === false;
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>第 2 步 · 安装方式与许可协议</strong></div>'
      + '<div class="ba-settings-form-grid">'
      + '<label class="ba-settings-field"><span class="ba-settings-label">部署方式</span><select class="blora-input" data-sl-field="method">'
      + '<option value="native"' + (f.method !== 'docker' ? ' selected' : '') + '>原生发行包（推荐，托管本机进程）</option>'
      + '<option value="docker"' + (f.method === 'docker' ? ' selected' : '') + '>Docker 容器（使用 motricseven7/snowluma）</option>'
      + '</select></label>'
      + '<label class="ba-settings-field"><span class="ba-settings-label">发行包版本类型</span><select class="blora-input" data-sl-field="flavor">'
      + '<option value="full"' + (f.flavor !== 'lite' ? ' selected' : '') + '>完整版（体积较大，优先自带运行时/依赖）</option>'
      + '<option value="lite"' + (f.flavor === 'lite' ? ' selected' : '') + '>Lite 版（体积更小，需本机 Node 24.22.1+ 或 26.12.1+）</option>'
      + '</select></label>'
      + field('版本号（留空自动获取最新正式版）', 'version', f.version, { placeholder: '如 2.4.2 或 latest' })
      + field('GitHub 镜像/加速前缀（可选）', 'mirror', f.mirror, { placeholder: '如 https://ghproxy.com（留空直连 GitHub）' })
      + field('GitHub 仓库（可选）', 'githubRepo', f.githubRepo, { placeholder: '默认 TomyJan/SnowLuma（原主仓库已停更），一般无需修改' })
      + field('离线安装包路径（可选）', 'localPackage', f.localPackage, { placeholder: '本机 .tar.gz / .zip 路径，填后跳过在线下载' })
      + field('Docker 镜像（Docker 模式使用）', 'dockerImage', f.dockerImage, { placeholder: 'motricseven7/snowluma' })
      + '</div>'
      + '<div class="ba-settings-consent-box">'
      + '<h4>许可协议</h4>'
      + '<p>SnowLuma 是独立第三方项目，采用<strong>源码可见非商业许可</strong>（非 OSI 开源许可），与腾讯/QQ 无隶属或授权关系。商业使用或公开发布修改版需事先取得书面授权。</p>'
      + '<p class="ba-settings-muted">协议原文：EULA.md · PRIVACY.md · LICENSE（<code>https://github.com/TomyJan/SnowLuma</code>）</p>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="acceptEula"' + (f.acceptEula ? ' checked' : '') + '><span>我已阅读并同意 SnowLuma《最终用户许可协议》（EULA）</span></label>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="acceptPrivacy"' + (f.acceptPrivacy ? ' checked' : '') + '><span>我已阅读并同意 SnowLuma《隐私政策》（PRIVACY）</span></label>'
      + '</div></section>';
  }

  function renderStatusCommandCard(state) {
    const s = (state && state.status) || {};
    const enabled = s.statusCommandEnabled !== false;
    const busy = Boolean(state && state.panelBusy);
    return '<section class="ba-settings-card ba-settings-form-section" data-sl-status-command-card>'
      + '<div class="ba-connect-card__head"><strong>#sl 状态回复</strong>'
      + badge(enabled ? '已开启' : '已关闭', enabled ? 'ok' : 'muted', false)
      + '</div>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-action="toggle-status-command" data-enabled="' + (enabled ? 'false' : 'true') + '"' + (enabled ? ' checked' : '') + (busy ? ' disabled' : '') + '><span>允许 SnowLuma 回复 #sl 状态查询</span></label>'
      + '<p class="ba-settings-hint">开启后，QQ 群聊或私聊中发送 #sl 会收到 SnowLuma 的版本、平台与运行时长状态信息；关闭后不再自动回复。</p>'
      + '</section>';
  }

  function renderStepConfig(state) {
    const f = state.form || initialForm();
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>第 3 步 · OneBot 连接模式与 Blora 渠道</strong></div>'
      + '<div class="ba-settings-form-grid">'
      + '<label class="ba-settings-field"><span class="ba-settings-label">连接模式</span><select class="blora-input" data-sl-field="mode">'
      + optionsHtml(CONNECTION_MODES, f.mode) + '</select>'
      + '<span class="ba-settings-hint">四种模式全部支持；正向 WebSocket 最省事，跨机/多容器可用反向 WS 或 HTTP 上报</span></label>'
      + field('OneBot accessToken（留空自动生成）', 'token', f.token, {
        type: 'password',
        placeholder: '至少 16 个字符；留空自动生成高强度令牌',
        hint: '令牌同时写入 SnowLuma 网络配置和 Blora 渠道，两端自动保持一致。',
      })
      + field('Blora 渠道 ID', 'channelId', f.channelId, { placeholder: 'snowluma-main' })
      + field('渠道显示名称（可选）', 'channelName', f.channelName, { placeholder: '如：QQ 主号' })
      + field('绑定工作区（可选）', 'workspace', f.workspace, { placeholder: '留空使用 daemon 默认工作区' })
      + '<label class="ba-settings-field"><span class="ba-settings-label">权限模式</span><select class="blora-input" data-sl-field="permissionMode">'
      + optionsHtml([
        { value: 'auto', label: 'auto（推荐）· 高危操作需 IM 审批' },
        { value: 'ask', label: 'ask · 每次写文件/执行命令都审批' },
        { value: 'plan', label: 'plan · 只读计划模式' },
      ], f.permissionMode) + '</select></label>'
      + '<label class="ba-settings-field"><span class="ba-settings-label">私聊访问策略</span><select class="blora-input" data-sl-field="dmPolicy">'
      + optionsHtml(DM_OPTIONS, f.dmPolicy) + '</select></label>'
      + '<label class="ba-settings-field"><span class="ba-settings-label">群聊访问策略</span><select class="blora-input" data-sl-field="groupPolicy">'
      + optionsHtml(GROUP_OPTIONS, f.groupPolicy) + '</select></label>'
      + field('回调基础地址（反向/上报跨机时填写）', 'webhookBaseUrl', f.webhookBaseUrl, {
        placeholder: '默认同 daemon 地址；SnowLuma 跨机访问 Blora 时填 http://<Blora可达IP>:端口',
      })
      + field('自定义 WebUI 初始密码（可选）', 'webuiPassword', f.webuiPassword, {
        type: 'password',
        placeholder: '留空自动生成；长度建议 10 位以上含大小写与特殊符号',
      })
      + '<label class="ba-settings-field"><span class="ba-settings-label">已有 OneBot 配置处理</span><select class="blora-input" data-sl-field="configPolicy">'
      + optionsHtml([
        { value: 'overwrite', label: '覆盖并自动备份原 onebot.json（推荐）' },
        { value: 'merge', label: '合并：保留其他节点，追加/更新 Blora 节点' },
        { value: 'skip', label: '跳过写入：完全手动配置 SnowLuma' },
      ], f.configPolicy) + '</select></label>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="autoStart"' + (f.autoStart ? ' checked' : '') + '><span>随 Blora daemon 启动时自动拉起 SnowLuma</span></label>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="statusCommandEnabled"' + (f.statusCommandEnabled !== false ? ' checked' : '') + '><span>允许 SnowLuma 回复 #sl 状态查询</span></label>'
      + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="allowAllUsers"' + (f.allowAllUsers ? ' checked' : '') + '><span>允许所有用户（仅策略为 open 时需要）</span></label>'
      + '</div>'
      + '<pre class="ba-sl-hint-box">' + escapeHtml(callbackHint(f, state.daemonBase)) + '</pre>'
      + '</section>';
  }

  function renderProgress(state) {
    const job = state.job || {};
    const pct = Math.max(0, Math.min(100, Number(job.progress) || 0));
    const running = job.state === 'running';
    const failed = job.state === 'failed';
    const completed = job.state === 'completed';
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>部署任务进度</strong>'
      + (running ? badge('进行中', 'busy', true) : failed ? badge('失败', 'danger', false) : completed ? badge('已完成', 'ok', false) : '') + '</div>'
      + '<div class="ba-sl-progress"><div class="ba-sl-progress__bar" style="width:' + pct + '%"></div></div>'
      + '<p>' + (running ? starHtml() + ' ' : '') + '<strong>' + escapeHtml(job.message || (running ? '正在执行…' : '尚未开始')) + '</strong>（' + pct + '%）</p>'
      + (job.stage ? '<p class="ba-settings-muted">当前阶段：' + escapeHtml(job.stage) + '</p>' : '')
      + '</section>';
  }

  function renderStepDownload(state) {
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>第 4 步 · 下载与校验安装</strong></div>'
      + '<p class="ba-settings-hint">下载后校验 SHA-256，在临时目录解压并替换安装。</p>'
      + '</section>'
      + renderProgress(state);
  }

  function renderStepStart(state) {
    const s = state.status || {};
    const f = state.form || {};
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>第 5 步 · 启动服务与 WebUI 就绪</strong>'
      + (s.running ? badge('运行中', 'ok', false) : badge('未运行', 'warn', false)) + '</div>'
      + '<div class="ba-connect-detail__grid">'
      + '<span>WebUI 地址</span><span><code>' + escapeHtml(s.webuiUrl || ('http://127.0.0.1:' + (f.webuiPort || 5099))) + '</code></span>'
      + '<span>初始登录密码</span><span>'
      + (s.webuiPassword
        ? '<code data-sl-secret-text="webuiPassword">' + escapeHtml(state.revealSecret ? s.webuiPassword : '••••••••••••') + '</code> '
          + '<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-sl-action="reveal-secret" data-key="webuiPassword">' + (state.revealSecret ? '隐藏' : '显示') + '</button> '
          + '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="copy-text" data-copy="' + escapeHtml(s.webuiPassword) + '">复制密码</button>'
        : '自动生成中（启动后显示）')
      + '</span>'
      + '</div>'
      + renderQqQrBox(state)
      + '<p class="ba-settings-hint">进入下一步后点击「打开 SnowLuma WebUI」即可在浏览器中自动登录（无需手动输入密码）。初始密码仅作备用；若手动改密后自动登录失效，可在登录页输入新密码。</p>'
      + '</section>'
      + renderLogs(state.logs);
  }

  function renderQqQrBox(state) {
    const s = (state && state.status) || {};
    const qr = s.qqRuntime && s.qqRuntime.qrLoginUrl;
    if (!qr) return '';
    return '<section class="ba-settings-card ba-settings-form-section" data-sl-qq-qr>'
      + '<div class="ba-connect-card__head"><strong>QQ 扫码登录</strong>'
      + badge('已自动拉起 QQ', 'ok', false) + '</div>'
      + '<p class="ba-settings-hint">Blora 已自动安装并拉起 QQ 完成注入。请用手机 QQ 打开下方链接或扫码（也可刷新后重新获取最新二维码）：</p>'
      + '<p><a href="' + escapeHtml(qr) + '" target="_blank" rel="noopener">' + escapeHtml(qr) + '</a></p>'
      + '<p class="ba-settings-muted">扫码确认登录后，SnowLuma 会自动开启 OneBot 服务，Blora 渠道将自动从「重连中」变为「在线」。</p>'
      + '</section>';
  }

  function renderStepQq(state) {
    const s = state.status || {};
    const test = state.testResult || {};
    const webui = s.webuiUrl || '';
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>第 6 步 · 接入 QQ 账号并验证 OneBot 连接</strong></div>'
      + '<ol class="ba-sl-guide">'
      + '<li>在电脑上安装并启动 QQ 客户端，使用你希望作为机器人的 QQ 号登录（建议先在 QQ 设置中保持在线）。</li>'
      + '<li>点击下方「打开 SnowLuma WebUI（自动登录）」直接进入管理后台，无需手动输入密码。</li>'
      + '<li>Blora 已默认开启 QQ 进程自动发现/自动加载；在 WebUI「概览 / QQ 进程」页确认对应 QQ 账号已变为已接入/在线状态。</li>'
      + '<li>回到本页点击下方「测试 OneBot 连接」检查 <code>get_login_info</code> 是否返回 QQ 账号信息；通过后点击「下一步」完成向导。</li>'
      + '</ol>'
      + '<div class="ba-settings-actions">'
      + (webui ? '<button type="button" class="blora-button" data-variant="primary" data-sl-action="open-webui" data-url="' + escapeHtml(webui) + '" data-auto-url="' + escapeHtml(s.webuiAutoLoginUrl || '') + '">打开 SnowLuma WebUI（自动登录）</button>' : '')
      + '<button type="button" class="blora-button" data-variant="outline" data-sl-action="test-connection"' + (state.testing ? ' disabled' : '') + '>'
      + (state.testing ? starHtml() + ' 测试中' : '测试 OneBot 连接') + '</button>'
      + '</div>'
      + (test && (test.hint || test.message)
        ? '<div class="ba-settings-notice" data-tone="' + (test.ok ? 'success' : 'info') + '">'
          + escapeHtml(test.hint || test.message)
          + (test.loginInfo && test.loginInfo.nickname
            ? '<div class="ba-settings-muted">QQ：' + escapeHtml(test.loginInfo.nickname) + '（' + escapeHtml(String(test.loginInfo.user_id || '')) + '）</div>'
            : '')
          + '</div>'
        : '')
      + '</section>';
  }

  function renderStepDone(state) {
    const s = state.status || {};
    const detail = (state.job && state.job.detail) || {};
    const f = state.form || {};
    const webui = s.webuiUrl || detail.webuiUrl || '';
    return '<section class="ba-settings-card ba-settings-form-section">'
      + '<div class="ba-connect-card__head"><strong>SnowLuma 接入完成</strong>' + badge('已就绪', 'ok', false) + '</div>'
      + '<div class="ba-connect-detail__grid">'
      + '<span>运行版本</span><span>' + escapeHtml(s.version || detail.version || '-') + '</span>'
      + '<span>WebUI 管理后台</span><span>' + escapeHtml(webui || '-') + '</span>'
      + '<span>Blora 渠道 ID</span><span>' + escapeHtml(s.channelId || f.channelId) + '</span>'
      + '<span>连接模式</span><span>' + escapeHtml(s.mode || f.mode) + '</span>'
      + '<span>OneBot 状态</span><span>' + (s.running ? 'SnowLuma 进程运行中' : 'SnowLuma 未运行') + '</span>'
      + '</div>'
      + '<p class="ba-settings-hint">接下来可直接在 QQ 私聊机器人或群内 @ 机器人使用 Blora Agent。首次私聊的用户按你设置的策略完成配对审批（可在「IM 渠道 → 配对审批」批准）。</p>'
      + '<div class="ba-settings-actions">'
      + (webui ? '<button type="button" class="blora-button" data-variant="primary" data-sl-action="open-webui" data-url="' + escapeHtml(webui) + '" data-auto-url="' + escapeHtml(s.webuiAutoLoginUrl || '') + '">打开 SnowLuma WebUI（自动登录）</button>' : '')
      + '<button type="button" class="blora-button" data-variant="outline" data-sl-action="goto-channels">前往 Blora 渠道管理</button>'
      + '<button type="button" class="blora-button" data-variant="ghost" data-sl-action="back-panel">返回部署管理面板</button>'
      + '</div></section>';
  }

  function renderWizard(state) {
    const step = state.step || 1;
    const running = state.job && state.job.state === 'running';
    let body = '';
    switch (step) {
      case 1: body = renderStepEnv(state); break;
      case 2: body = renderStepOptions(state); break;
      case 3: body = renderStepConfig(state); break;
      case 4: body = renderStepDownload(state); break;
      case 5: body = renderStepStart(state); break;
      case 6: body = renderStepQq(state); break;
      default: body = renderStepDone(state); break;
    }

    let nav = '';
    if (step === 1 || step === 2 || step === 3) {
      nav = '<div class="ba-settings-sticky-bar">'
        + (step > 1 ? '<button type="button" class="blora-button" data-variant="outline" data-sl-action="prev-step">上一步</button>' : '<button type="button" class="blora-button" data-variant="ghost" data-sl-action="back-panel">取消并返回</button>')
        + '<button type="button" class="blora-button" data-variant="primary" data-sl-action="next-step">' + (step === 3 ? '安装并配置' : '下一步') + '</button>'
        + '</div>';
    } else if (step === 4) {
      nav = '<div class="ba-settings-sticky-bar">'
        + (running
          ? '<button type="button" class="blora-button" data-variant="outline" data-sl-action="cancel-job">取消任务</button>'
          : '<button type="button" class="blora-button" data-variant="primary" data-sl-action="advance-after-download">' + (state.job && state.job.state === 'completed' ? '查看启动结果' : '重试部署') + '</button>')
        + '</div>';
    } else if (step === 5) {
      nav = '<div class="ba-settings-sticky-bar">'
        + '<button type="button" class="blora-button" data-variant="outline" data-sl-action="refresh-status">刷新状态</button>'
        + '<button type="button" class="blora-button" data-variant="primary" data-sl-action="next-step">下一步：接入 QQ</button>'
        + '</div>';
    } else if (step === 6) {
      nav = '<div class="ba-settings-sticky-bar">'
        + '<button type="button" class="blora-button" data-variant="outline" data-sl-action="prev-step">上一步</button>'
        + '<button type="button" class="blora-button" data-variant="primary" data-sl-action="next-step">完成向导</button>'
        + '</div>';
    }

    return '<div class="ba-sl-wizard" data-sl-wizard>'
      + renderStepper(step)
      + renderNotice(state)
      + body
      + nav
      + '</div>';
  }

  function renderPanel(state) {
    const s = state.status || {};
    const running = Boolean(s.running);
    const installed = Boolean(s.installed);
    const busy = Boolean(state.panelBusy);
    const actions = [];
    if (installed) {
      actions.push('<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-sl-action="open-webui" data-url="' + escapeHtml(s.webuiUrl || '') + '" data-auto-url="' + escapeHtml(s.webuiAutoLoginUrl || '') + '">打开 SnowLuma WebUI（自动登录）</button>');
      actions.push('<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="open-wizard">重新配置 / 安装向导</button>');
    } else {
      actions.push('<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-sl-action="open-wizard">安装 SnowLuma</button>');
    }
    if (installed) {
      actions.push('<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="process-start"' + (busy || running ? ' disabled' : '') + '>启动</button>');
      actions.push('<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="process-stop"' + (busy || !running ? ' disabled' : '') + '>停止</button>');
      actions.push('<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="process-restart"' + (busy || !running ? ' disabled' : '') + '>重启</button>');
      actions.push('<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="upgrade"' + (busy ? ' disabled' : '') + '>检查并升级到最新版</button>');
      if (s.previousVersion) {
        actions.push('<button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-sl-action="rollback">回滚到 v' + escapeHtml(s.previousVersion) + '</button>');
      }
      actions.push('<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="test-connection">测试 OneBot 连接</button>');
      actions.push('<button type="button" class="blora-button ba-settings-danger-btn" data-variant="ghost" data-size="sm" data-sl-action="uninstall">卸载</button>');
    }
    const uninstallPanel = state.showUninstall
      ? '<section class="ba-settings-card ba-settings-form-section" data-sl-uninstall-box>'
        + '<div class="ba-connect-card__head"><strong>卸载 SnowLuma</strong></div>'
        + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="uninstallPurgeData"><span>同时删除 SnowLuma 数据目录（config、数据库、账号缓存；默认保留）</span></label>'
        + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="uninstallRemoveChannel" checked><span>同时删除关联的 Blora 渠道配置</span></label>'
        + '<label class="ba-settings-field ba-settings-check"><input type="checkbox" data-sl-field="uninstallDeleteRuntime" checked><span>删除已安装的运行时版本文件</span></label>'
        + '<div class="ba-settings-actions">'
        + '<button type="button" class="blora-button ba-settings-danger-btn" data-variant="primary" data-sl-action="confirm-uninstall">确认卸载</button>'
        + '<button type="button" class="blora-button" data-variant="outline" data-sl-action="cancel-uninstall">取消</button>'
        + '</div></section>'
      : '';

    const testHtml = state.testResult && state.testResult.hint
      ? '<div class="ba-settings-notice" data-tone="' + (state.testResult.ok ? 'success' : 'info') + '">' + escapeHtml(state.testResult.hint) + '</div>'
      : '';
    const diagnosisHtml = s.diagnosis
      ? '<div class="ba-settings-notice" data-tone="' + (s.channelOnline ? 'success' : 'info') + '" data-sl-diagnosis>' + escapeHtml(s.diagnosis) + '</div>'
      : '';

    return '<div class="ba-sl-panel" data-sl-panel>'
      + '<div class="ba-settings-toolbar"><div><h3 class="ba-settings-heading">SnowLuma（QQ OneBot v11）部署与管理</h3>'
      + '<p class="ba-settings-muted">在 Blora Agent 内安装并托管 SnowLuma，同时写入 OneBot 配置和 Blora 渠道。</p></div>'
      + '<div class="ba-settings-actions">'
      + '<button type="button" class="blora-button" data-variant="outline" data-size="sm" data-sl-action="refresh-status">' + (state.loading ? starHtml() + ' ' : '') + '刷新</button>'
      + '</div></div>'
      + renderNotice(state)
      + testHtml
      + diagnosisHtml
      + renderStatusSummary(state)
      + renderStatusCommandCard(state)
      + renderQqQrBox(state)
      + (running ? '<p class="ba-settings-hint">登录后台无需手动输密码：点击上方「打开 SnowLuma WebUI（自动登录）」直接进入，然后在「QQ 进程」页确认 QQ 已接入。初始密码仅在自动登录失败时备用。</p>' : '')
      + '<div class="ba-settings-actions ba-sl-actions-row">' + actions.join('') + '</div>'
      + renderUninstallBox(uninstallPanel)
      + renderLogs(state.logs)
      + '</div>';
  }

  function renderUninstallBox(html) {
    return html || '';
  }

  function renderBody(state) {
    return state && state.mode === 'wizard' ? renderWizard(state) : renderPanel(state || {});
  }

  const api = {
    STAR_SEQUENCE,
    CONNECTION_MODES,
    WIZARD_STEPS,
    escapeHtml,
    starChar,
    starHtml,
    initialForm,
    formFromStatus,
    buildInstallPayload,
    validateWizardStep,
    callbackHint,
    renderBody,
    renderWizard,
    renderPanel,
  };
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
  if (typeof window !== 'undefined') {
    window.BloraSnowLuma = api;
  }
})();
