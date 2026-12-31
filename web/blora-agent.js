(function () {
  'use strict';

  // Mirrors crates/blora-tui/src/view.rs SPINNER and
  // text_helpers::spinner(tick): the same ping-pong star sequence the TUI
  // shows while Blora is working.
  const BLORA_STAR_SPINNER = [
    '✦', '✧', '✩', '✪', '✫', '✬', '✭', '✮', '✯', '✰',
    '✴', '✵', '✶', '✷', '✸', '✹', '✺', '✻', '✼', '✽',
  ];

  function bloraStar(tick) {
    const count = BLORA_STAR_SPINNER.length;
    const period = 2 * (count - 1);
    const step = ((Number(tick) || 0) % period + period) % period;
    return BLORA_STAR_SPINNER[step < count ? step : period - step];
  }

  const IM_PLATFORM_LABELS = ['QQ', '飞书', '企微', '微信', 'bluebubbles'];

  function imChatKind(title) {
    const text = String(title || '').trim();
    const sep = text.indexOf(' · ');
    if (sep <= 0) return '';
    const prefix = text.slice(0, sep);
    if (prefix.endsWith('群')) {
      const base = prefix.slice(0, -1);
      return (!base || IM_PLATFORM_LABELS.includes(base)) ? 'group' : '';
    }
    return IM_PLATFORM_LABELS.includes(prefix) ? 'dm' : '';
  }

  function threadMode(thread) {
    return String((thread && (thread.mode || thread.agentMode)) || 'code').toLowerCase();
  }

  const BA_LOADER_INTERVAL = 420;
  // Shared registry for Web slash commands: autocomplete, alias lookup and `/help`
  // all derive from this table so they stay consistent.
  const BA_SLASH_SPECS = [
    { name: 'help', aliases: ['?'], args: '[关键词]', desc: '列出斜杠命令，或按关键词筛选', group: '常用' },
    { name: 'connect', aliases: [], args: '[login|key|pair]', desc: '连接 CrewRouter（模型登录、API Key 接入与远程配对）', group: '常用' },
    { name: 'settings', aliases: [], args: '', desc: '打开设置（含 IM 渠道图形配置）', group: '常用' },
    { name: 'channels', aliases: ['im'], args: '', desc: '管理微信、飞书、企微、iMessage 渠道与配对（在设置中打开）', group: '常用' },
    { name: 'new', aliases: ['clear'], args: '', desc: '新开会话（/clear 同义）', group: '常用' },
    { name: 'model', aliases: ['m'], args: '[名称或 ID]', desc: '不带参数打开模型库，带参数直接切换模型', group: '常用' },
    { name: 'copy', aliases: [], args: '', desc: '复制最后一条助手回复到剪贴板', group: '常用' },
    { name: 'status', aliases: [], args: '', desc: '查看连接器、模型、权限与运行状态', group: '运行与上下文' },
    { name: 'cancel', aliases: ['stop'], args: '', desc: '停止当前正在运行的任务', group: '运行与上下文' },
    { name: 'context', aliases: [], args: '', desc: '查看 token 用量、事件序号、模型与工作区上下文', group: '运行与上下文' },
    { name: 'compact', aliases: [], args: '', desc: '压缩当前会话历史并重新加载记录', group: '运行与上下文' },
    { name: 'checkpoint', aliases: [], args: '[备注]', desc: '写入恢复检查点', group: '运行与上下文' },
    { name: 'usage', aliases: [], args: '', desc: '查看本会话 token 消耗统计', group: '运行与上下文' },
    { name: 'tasks', aliases: [], args: '', desc: '列出后台任务', group: '运行与上下文' },
    { name: 'approvals', aliases: [], args: '', desc: '列出待审批请求', group: '运行与上下文' },
    { name: 'sessions', aliases: ['ls-sessions'], args: '', desc: '打开会话列表弹窗，点击切换会话', group: '会话管理' },
    { name: 'goto', aliases: ['open', 'switch'], args: '[ID、序号或标题]', desc: '切换会话；不带参数打开会话选择器', group: '会话管理' },
    { name: 'next', aliases: [], args: '', desc: '切换到下一个会话', group: '会话管理' },
    { name: 'prev', aliases: [], args: '', desc: '切换到上一个会话', group: '会话管理' },
    { name: 'id', aliases: [], args: '', desc: '显示当前会话 ID', group: '会话管理' },
    { name: 'pwd', aliases: [], args: '', desc: '显示当前工作区路径', group: '会话管理' },
    { name: 'fork', aliases: [], args: '', desc: '分叉当前会话并打开副本', group: '会话管理' },
    { name: 'archive', aliases: [], args: '', desc: '归档当前会话（可用 /resume 恢复）', group: '会话管理' },
    { name: 'resume', aliases: [], args: '<ID或标题>', desc: '恢复已归档的会话', group: '会话管理', needsArg: true },
    { name: 'reload', aliases: [], args: '', desc: '刷新会话、模型与连接器列表', group: '会话管理' },
    { name: 'export', aliases: [], args: '', desc: '导出当前会话为 JSON 文件', group: '会话管理' },
    { name: 'permission', aliases: ['permissions', 'policy'], args: '[模式]', desc: '查看或设置权限：auto / acceptEdits / default / plan / bypassPermissions', group: '权限与模式' },
    { name: 'plan', aliases: [], args: '[on|off]', desc: '切换到只读 Plan 权限（off 恢复 auto）', group: '权限与模式' },
    { name: 'yes', aliases: [], args: '[on|off]', desc: '开启 bypassPermissions 全部允许（off 恢复 auto）', group: '权限与模式' },
    { name: 'no', aliases: [], args: '', desc: '恢复自动权限模式 auto', group: '权限与模式' },
    { name: 'auto', aliases: [], args: '[on|off]', desc: '切换自动权限模式 auto', group: '权限与模式' },
    { name: 'mode', aliases: [], args: '[code|work|agent|group]', desc: '查看或切换会话运行模式', group: '权限与模式' },
    { name: 'code', aliases: [], args: '', desc: '以 code（编码）模式新开会话', group: '权限与模式' },
    { name: 'work', aliases: [], args: '', desc: '以 work（办公）模式新开会话', group: '权限与模式' },
    { name: 'agent', aliases: [], args: '', desc: '以 agent（智能体）模式新开会话', group: '权限与模式' },
    { name: 'group', aliases: [], args: '', desc: '打开 Group 群聊页面（需 QQ 在线）', group: '权限与模式' },
    { name: 'memory', aliases: ['mem'], args: '[键名]', desc: '列出工作区记忆或查看指定键', group: '记忆与扩展' },
    { name: 'remember', aliases: [], args: '<键>=<内容>', desc: '保存一条工作区记忆', group: '记忆与扩展', needsArg: true },
    { name: 'recall', aliases: [], args: '<关键词>', desc: '按关键词搜索工作区记忆', group: '记忆与扩展', needsArg: true },
    { name: 'forget', aliases: [], args: '<键>', desc: '删除指定键名的记忆', group: '记忆与扩展', needsArg: true },
    { name: 'skills', aliases: [], args: '', desc: '列出当前工作区可用技能', group: '记忆与扩展' },
    { name: 'plugins', aliases: [], args: '', desc: '列出已安装插件', group: '记忆与扩展' },
    { name: 'mcp', aliases: [], args: '', desc: '列出 MCP 服务器及连接状态', group: '记忆与扩展' },
    { name: 'git', aliases: [], args: '', desc: '查看 Git 分支与增删行数统计', group: 'Git' },
    { name: 'diff', aliases: [], args: '', desc: '查看 Git 工作区 diff', group: 'Git' },
    { name: 'log', aliases: [], args: '', desc: '查看最近 Git 提交记录', group: 'Git' },
    { name: 'files', aliases: ['ls'], args: '', desc: '列出 Git 变更文件', group: 'Git' },
  ];

  const BA_SLASH_BY_TOKEN = (() => {
    const map = new Map();
    for (const spec of BA_SLASH_SPECS) {
      map.set(spec.name, spec);
      for (const alias of spec.aliases) if (!map.has(alias)) map.set(alias, spec);
    }
    return map;
  })();

  function matchBaSlash(input) {
    const raw = String(input || '');
    if (!/^\/\S*$/.test(raw)) return [];
    const query = raw.slice(1).toLowerCase();
    if (!query) return BA_SLASH_SPECS.slice(0, 16);
    const ranked = [];
    BA_SLASH_SPECS.forEach((spec, order) => {
      const name = spec.name;
      let score = -1;
      if (name === query) score = 0;
      else if (name.startsWith(query)) score = 1;
      else if (spec.aliases.some(alias => alias === query)) score = 1;
      else if (spec.aliases.some(alias => alias.startsWith(query))) score = 2;
      else if (name.includes(query)) score = 3;
      if (score >= 0) ranked.push({ spec, score, order });
    });
    return ranked.sort((a, b) => a.score - b.score || a.order - b.order).slice(0, 12).map(item => item.spec);
  }

  function safeSeriesIconUrl(value) {
    const raw = String(value ?? '').trim();
    if (!raw || raw.includes('\\') || /[\u0000-\u001f\u007f]/.test(raw)) return '';
    if (raw.startsWith('/')) {
      if (raw.startsWith('//') || /[?#]/.test(raw)) return '';
      if (!/^\/icons\/[a-z0-9_./-]+$/i.test(raw)) return '';
      return raw.split('/').some(segment => segment === '.' || segment === '..') ? '' : raw;
    }
    if (!/^https?:\/\//i.test(raw)) return '';
    try {
      const parsed = new URL(raw);
      return (parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname ? parsed.href : '';
    } catch (_) {
      return '';
    }
  }

  function modelSeriesIconHtml(model, escape) {
    const iconUrl = safeSeriesIconUrl(model?.series_icon_url);
    return iconUrl
      ? `<img class="ba-model-series-icon" src="${escape(iconUrl)}" alt="" onerror="this.remove()">`
      : '';
  }

  const BA_LOADER_SHAPES = (() => {
    const starD = (n, outer = 44, inner = 18, start = -90) => {
      const pts = [];
      for (let i = 0; i < n * 2; i += 1) {
        const r = i % 2 === 0 ? outer : inner;
        const a = (start + i * 180 / n) * Math.PI / 180;
        pts.push(`${(50 + r * Math.cos(a)).toFixed(2)} ${(50 + r * Math.sin(a)).toFixed(2)}`);
      }
      return `M${pts.join(' L')} Z`;
    };
    const polyD = (n, r = 40, start = -90) => {
      const pts = [];
      for (let i = 0; i < n; i += 1) {
        const a = (start + i * 360 / n) * Math.PI / 180;
        pts.push(`${(50 + r * Math.cos(a)).toFixed(2)} ${(50 + r * Math.sin(a)).toFixed(2)}`);
      }
      return `M${pts.join(' L')} Z`;
    };
    const burstD = (count, innerR, outerR) => {
      const parts = [];
      for (let i = 0; i < count; i += 1) {
        const a = i * (360 / count) * Math.PI / 180;
        parts.push(`M${(50 + innerR * Math.cos(a)).toFixed(2)} ${(50 + innerR * Math.sin(a)).toFixed(2)} L${(50 + outerR * Math.cos(a)).toFixed(2)} ${(50 + outerR * Math.sin(a)).toFixed(2)}`);
      }
      return parts.join(' ');
    };
    const circleD = (r) => `M50 ${50 - r} a${r} ${r} 0 1 0 0.01 0 Z`;
    const hexagramD = () => {
      const up = [];
      const dn = [];
      for (let i = 0; i < 3; i += 1) {
        const a1 = (-90 + i * 120) * Math.PI / 180;
        up.push(`${(50 + 42 * Math.cos(a1)).toFixed(2)} ${(50 + 42 * Math.sin(a1)).toFixed(2)}`);
        const a2 = (30 + i * 120) * Math.PI / 180;
        dn.push(`${(50 + 42 * Math.cos(a2)).toFixed(2)} ${(50 + 42 * Math.sin(a2)).toFixed(2)}`);
      }
      return `M${up.join(' L')} Z M${dn.join(' L')} Z`;
    };
    const gearD = (teeth, outerR, innerR) => {
      const total = teeth * 4;
      const pts = [];
      for (let i = 0; i < total; i += 1) {
        const m = i % 4;
        const r = m === 0 || m === 1 ? outerR : innerR;
        const a = (i * 360 / total) * Math.PI / 180;
        pts.push(`${(50 + r * Math.cos(a)).toFixed(2)} ${(50 + r * Math.sin(a)).toFixed(2)}`);
      }
      return `M${pts.join(' L')} Z`;
    };
    const map = {
      star4: { d: starD(4, 45, 14), mode: 'stroke', sw: 5 },
      star5: { d: starD(5, 45, 18), mode: 'stroke', sw: 5 },
      star6: { d: starD(6, 44, 20), mode: 'stroke', sw: 5 },
      star7: { d: starD(7, 44, 21), mode: 'stroke', sw: 4.5 },
      star8: { d: starD(8, 44, 22), mode: 'stroke', sw: 4.5 },
      star9: { d: starD(9, 44, 24), mode: 'stroke', sw: 4 },
      star10: { d: starD(10, 44, 26), mode: 'stroke', sw: 4 },
      star12: { d: starD(12, 44, 30), mode: 'stroke', sw: 3.5 },
      star15: { d: starD(15, 44, 34), mode: 'stroke', sw: 3 },
      star3f: { d: starD(3, 45, 20), mode: 'fill' },
      star4f: { d: starD(4, 45, 14), mode: 'fill' },
      star5f: { d: starD(5, 45, 18), mode: 'fill' },
      star6f: { d: starD(6, 44, 20), mode: 'fill' },
      star8f: { d: starD(8, 44, 22), mode: 'fill' },
      star10f: { d: starD(10, 44, 26), mode: 'fill' },
      star12f: { d: starD(12, 44, 30), mode: 'fill' },
      sharp3: { d: starD(3, 47, 10), mode: 'stroke', sw: 4.5 },
      sharp5: { d: starD(5, 47, 12), mode: 'stroke', sw: 4.5 },
      sharp8: { d: starD(8, 47, 15), mode: 'stroke', sw: 4 },
      fat5: { d: starD(5, 40, 28), mode: 'stroke', sw: 5 },
      fat8: { d: starD(8, 40, 30), mode: 'stroke', sw: 5 },
      cross: { d: 'M50 6 L57 43 L94 50 L57 57 L50 94 L43 57 L6 50 L43 43 Z', mode: 'fill' },
      sparkle: { d: 'M50 6 Q54 46 94 50 Q54 54 50 94 Q46 54 6 50 Q46 46 50 6 Z', mode: 'fill' },
      hexagram: { d: hexagramD(), mode: 'stroke', sw: 4.5 },
      david: { d: hexagramD(), mode: 'fill' },
      burst4: { d: burstD(4, 12, 42), mode: 'stroke', sw: 6 },
      burst6: { d: burstD(6, 14, 42), mode: 'stroke', sw: 5 },
      burst8: { d: burstD(8, 15, 41), mode: 'stroke', sw: 5.5 },
      burst12: { d: burstD(12, 20, 42), mode: 'stroke', sw: 3.5 },
      burst16: { d: burstD(16, 22, 42), mode: 'stroke', sw: 3 },
      tri: { d: polyD(3, 42), mode: 'stroke', sw: 5 },
      sq: { d: polyD(4, 40, -45), mode: 'stroke', sw: 5 },
      penta: { d: polyD(5, 42), mode: 'stroke', sw: 5 },
      hexa: { d: polyD(6, 42), mode: 'stroke', sw: 5 },
      octa: { d: polyD(8, 42), mode: 'stroke', sw: 5 },
      deca: { d: polyD(10, 42), mode: 'stroke', sw: 5 },
      dot: { d: circleD(28), mode: 'fill' },
      circle: { d: circleD(38), mode: 'stroke', sw: 5 },
      ring: { d: circleD(36), mode: 'stroke', sw: 5.5, dash: [18, 12] },
      ringdot: { d: `${circleD(38)} ${circleD(12)}`, mode: 'fill', fillRule: 'evenodd' },
      gear6: { d: gearD(6, 42, 34), mode: 'fill' },
      gear8: { d: gearD(8, 42, 34), mode: 'fill' },
      gear12: { d: gearD(12, 42, 36), mode: 'stroke', sw: 3.5 },
    };
    const ids = ['star4', 'star5', 'star6', 'star7', 'star8', 'star9', 'star10', 'star12', 'star15', 'star3f', 'star4f', 'star5f', 'star6f', 'star8f', 'star10f', 'star12f', 'sharp3', 'sharp5', 'sharp8', 'fat5', 'fat8', 'cross', 'sparkle', 'hexagram', 'david', 'burst4', 'burst6', 'burst8', 'burst12', 'burst16', 'tri', 'sq', 'penta', 'hexa', 'octa', 'deca', 'dot', 'circle', 'ring', 'ringdot', 'gear6', 'gear8', 'gear12'];
    return ids.map(id => {
      const s = map[id];
      if (s.mode === 'fill') {
        const fr = s.fillRule === 'evenodd' ? ' fill-rule="evenodd"' : '';
        return `<path d="${s.d}" fill="currentColor" stroke="none"${fr}/>`;
      }
      const dash = s.dash ? ` stroke-dasharray="${s.dash.join(' ')}"` : '';
      return `<path d="${s.d}" fill="none" stroke="currentColor" stroke-width="${s.sw || 5}" stroke-linejoin="round" stroke-linecap="round"${dash}/>`;
    });
  })();

  const segmenter = typeof Intl.Segmenter === 'function' ? new Intl.Segmenter() : null;
  const motion = () => !(typeof window !== 'undefined' && window.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches);

  function hasDesktopBridge() {
    return typeof window !== 'undefined'
      && typeof window.__TAURI_INTERNALS__?.invoke === 'function';
  }

  function desktopInvoke(command, args) {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    if (typeof invoke !== 'function') return null;
    return invoke(command, args);
  }

  // Markdown can change the parent of previously streamed text when a delimiter closes.
  // Keep fade deadlines by visible text offset, not by the transient HTML nodes.
  function revealText(body, previous) {
    const text = body.textContent;
    const old = previous?.textContent || '';
    let start = 0;
    while (start < text.length && text[start] === old[start]) start++;
    const added = text.length - start;
    // Per-glyph spans only pay off for a small tail; long replies stream as plain text.
    if (!added || added > 200 || text.length > 6000 || body.childElementCount > 160) return;
    const now = performance.now();
    const times = new Map();
    for (const [offset, time] of previous?._fadeTimes || []) {
      if (offset < start && time + 200 > now) times.set(offset, time);
    }
    const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
    const nodes = [];
    while (walker.nextNode()) nodes.push(walker.currentNode);
    let offset = 0;
    let next = Math.max(now, ...times.values());
    const step = Math.min(24, 320 / Math.max(1, text.length - start));
    const floor = Math.max(0, start - 64);
    const first = Math.max(floor, Math.min(start, ...times.keys()));
    for (const node of nodes) {
      const base = offset;
      offset += node.length;
      if (offset <= first) continue;
      const fragment = document.createDocumentFragment();
      const skip = Math.max(0, first - base);
      if (skip) fragment.append(node.data.slice(0, skip));
      const tail = node.data.slice(skip);
      let pos = base + skip;
      for (const part of segmenter ? segmenter.segment(tail) : tail) {
        const char = part.segment ?? part;
        if (pos >= start && char.trim()) {
          next = Math.min(now + 320, next + step);
          times.set(pos, next);
        }
        if (times.has(pos)) {
          const span = document.createElement('span');
          span.className = 'ba-glyph';
          span.style.animationDelay = `${times.get(pos) - now}ms`;
          span.textContent = char;
          fragment.append(span);
        } else fragment.append(char);
        pos += char.length;
      }
      node.replaceWith(fragment);
    }
    body._fadeTimes = times;
    if (times.size) {
      clearTimeout(body._fadeCleanupTimer);
      body._fadeCleanupTimer = setTimeout(() => {
        if (!body.isConnected) return;
        body.querySelectorAll('.ba-glyph').forEach(span => span.replaceWith(span.firstChild));
        body.normalize();
        delete body._fadeTimes;
      }, 560);
    }
  }

  const watchScrollerQuery = window.matchMedia?.('(max-width: 380px) and (max-height: 520px)');
  const WATCH_THREAD_DOM_BUDGET = 180;
  const WATCH_MESSAGE_CHAR_LIMIT = 24000;
  const WATCH_PREVIEW_CHARS = 1800;
  const WATCH_ACTIVITY_ITEM_LIMIT = 4;
  const WATCH_NODE_RE = /<[a-z][a-z0-9:-]*(?:\s|>)/gi;
  const watchNodeCount = html => (String(html || '').match(WATCH_NODE_RE) || []).length;
  const messageText = (value) => {
    if (typeof value === 'string') return value;
    if (value == null) return '';
    if (typeof value === 'object') {
      try {
        const serialized = JSON.stringify(value);
        if (typeof serialized === 'string') return serialized;
      } catch (_) {}
    }
    return String(value);
  };
  const normalizeMessage = (source, index) => {
    if (!source || typeof source !== 'object' || typeof source.role !== 'string' || !source.role) return null;
    const normalized = {
      ...source,
      content: messageText(source.content),
      reasoning: messageText(source.reasoning),
      _cacheOwner: source,
      _sourceIndex: index,
      _endSourceIndex: index,
    };
    normalized._cacheToolCalls = source.tool_calls && typeof source.tool_calls === 'object'
      ? {
        ref: source.tool_calls,
        status: source.tool_calls.status,
        error: source.tool_calls.error,
        name: source.tool_calls.name,
        arguments: source.tool_calls.arguments,
      }
      : null;
    return normalized;
  };
  const watchMarkdownNeedsPreview = (text) => {
    const value = String(text || '');
    if (value.length > WATCH_MESSAGE_CHAR_LIMIT) return true;
    if (value.length < 2500) return false;
    let lists = 0;
    let tables = 0;
    let fences = 0;
    let headings = 0;
    for (const line of value.split('\n')) {
      if (/^\s{0,3}(?:[-*+]|\d+[.)])\s+/.test(line)) lists += 1;
      else if (/^\s*\|.*\|\s*$/.test(line)) tables += 1;
      else if (/^\s*(?:```|~~~)/.test(line)) fences += 1;
      else if (/^\s{0,3}#{1,6}\s+/.test(line)) headings += 1;
    }
    return fences > 2 || tables > 8 || lists > 12 || headings > 16
      || (value.length > 8000 && lists + tables + fences > 4);
  };
  const watchTextPreview = (text) => {
    const value = String(text || '');
    if (value.length <= WATCH_MESSAGE_CHAR_LIMIT) return { preview: value, truncated: false };
    const head = value.slice(0, WATCH_PREVIEW_CHARS);
    const tail = value.slice(-WATCH_PREVIEW_CHARS);
    const omitted = Math.max(0, value.length - head.length - tail.length);
    return { preview: `${head}\n\n… ${omitted} ${t('字符')} …\n\n${tail}`, truncated: true };
  };
  let watchLayout = Boolean(watchScrollerQuery?.matches);
  watchScrollerQuery?.addEventListener?.('change', (event) => {
    watchLayout = event.matches;
    const thread = document.getElementById('baThread');
    if (thread) {
      thread._baThreadWindow = null;
      thread.classList.toggle('ba-thread--watch', watchLayout);
    }
    window.BloraAgentPage?.renderThread?.(true);
  });
  const watchPageActive = () => watchLayout
    && !!document.getElementById('bloraAgentPage')?.classList.contains('active');
  const flushWatchRender = () => {
    if (document.hidden || !window.BloraAgentPage?._watchRenderDirty) return;
    requestAnimationFrame(() => {
      if (!document.hidden) window.BloraAgentPage?.renderThread?.(true);
    });
  };
  for (const type of ['crewrouter:page', 'pageshow', 'hashchange', 'popstate']) {
    window.addEventListener(type, flushWatchRender, { passive: true });
  }
  document.addEventListener('visibilitychange', flushWatchRender, { passive: true });
  const threadFollowState = new WeakMap();

  function followStateFor(thread) {
    const main = thread.closest?.('.ba-main');
    // Watch CSS moves scrolling from the thread to the full main column.
    const scroller = watchLayout && main ? main : thread;
    let state = threadFollowState.get(thread);
    if (state?.scroller === scroller) return state;
    state = { scroller, follow: true, pinFrame: 0, programmatic: false };
    threadFollowState.set(thread, state);
    scroller.addEventListener?.('scroll', () => {
      if (state.programmatic) {
        return;
      }
      state.follow = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop < 48;
    }, { passive: true });
    return state;
  }

  function pinToBottom(_thread, state) {
    if (!state.follow || state.pinFrame || !state.scroller.isConnected) return;
    if (typeof requestAnimationFrame !== 'function') {
      state.programmatic = true;
      state.scroller.scrollTop = 1e9;
      return;
    }
    state.pinFrame = requestAnimationFrame(() => {
      state.pinFrame = 0;
      if (!state.follow || !state.scroller.isConnected) return;
      state.programmatic = true;
      // Assigning a large value clamps to the maximum scroll position without
      // forcing a synchronous scrollHeight layout read on every delta.
      state.scroller.scrollTop = 1e9;
      requestAnimationFrame(() => { state.programmatic = false; });
    });
  }

  function updateThread(thread, rows, live) {
    const scrollState = followStateFor(thread);
    const compactWatch = watchLayout || thread.classList.contains('ba-thread--watch');
    const old = new Map();
    for (let node = thread.firstElementChild; node; node = node.nextElementSibling) {
      if (!node.dataset.exiting && node._rowKey) old.set(node._rowKey, node);
    }
    // The third tool wraps the first two in a group without changing their call IDs.
    let calls = null;
    if (!live) {
      calls = new Map();
      for (const node of thread.querySelectorAll('details[data-call]')) {
        if (node.dataset.call) calls.set(node.dataset.call, node.open);
      }
    }
    let cursor = thread.firstElementChild;
    for (const [key, html, identity, message] of rows) {
      let row = old.get(key);
      const source = identity || (html.includes(' cr-fade-in') ? html.replace(/ cr-fade-in"/g, '"') : html);
      let inPlace = false;
      const watchStreaming = compactWatch && watchLayout && message?.role === 'assistant'
        && page.streaming && !watchMarkdownNeedsPreview(String(message.content || ''));
      if (row && row._source !== source && message?.role === 'assistant'
        && row.classList.contains('ba-bubble--assistant') && (!compactWatch || watchStreaming)) {
        inPlace = page.updateStreamingBubble(row, message, live);
        // Keep the previous source while streaming so the final render can
        // replace the temporary plain-text stream with formatted Markdown.
        if (inPlace && !page.streaming) row._source = source;
      }
      if (!inPlace && (!row || row._source !== source)) {
        const fresh = Dom.parseHTML(html).firstElementChild;
        if (!fresh) continue;
        const thought = fresh.querySelector('.ba-thinking-detail pre') || (fresh.matches('.ba-thinking-detail') && fresh.querySelector('pre'));
        if (thought && live && motion() && !compactWatch && !fresh.matches('.ba-activity')) revealText(thought, row?.querySelector('pre'));
        const body = fresh.querySelector('.ba-markdown');
        const prev = row?.querySelector('.ba-markdown');
        if (body && prev && prev._source === body.innerHTML) body.replaceWith(prev);
        else if (body && live && motion() && !compactWatch) {
          body._source = body.innerHTML;
          revealText(body, prev);
        } else if (body) body._source = body.innerHTML;
        for (const tool of fresh.querySelectorAll('details[data-call]')) {
          if (calls?.has(tool.dataset.call)) {
            tool.open = calls.get(tool.dataset.call);
            if (tool.open && !row) fresh.open = true;
          }
        }
        if (row) {
          const details = new Map([...row.querySelectorAll('details')].map((el, i) => [el.dataset.call || i, el]));
          fresh.querySelectorAll('details').forEach((el, i) => {
            const last = details.get(el.dataset.call || i);
            if (last && last.classList[0] === el.classList[0]) el.open = last.open;
          });
          if (row.matches('.ba-activity')) {
            const before = row.querySelector('.ba-activity__items');
            const after = fresh.querySelector('.ba-activity__items');
            const items = [...after.children].map((item, i) => [item.dataset.call || `item:${i}`, item.outerHTML]);
            updateThread(before, items, live);
            if (!row.firstElementChild.isEqualNode(fresh.firstElementChild)) row.firstElementChild.replaceWith(fresh.firstElementChild);
          } else if (row.matches('details') && fresh.matches('details')) {
            if (row.dataset.status !== fresh.dataset.status && fresh.dataset.status) row.dataset.status = fresh.dataset.status;
            row.replaceChildren(...fresh.childNodes);
          } else {
            if (row === cursor) cursor = fresh;
            row.replaceWith(fresh);
            row = fresh;
          }
        } else {
          row = fresh;
          if (!compactWatch) row.classList.add('cr-fade-in');
          const items = row.querySelector('.ba-activity__items');
          if (items) [...items.children].forEach((item, i) => {
            item._rowKey = item.dataset.call || `item:${i}`;
            item._source = item.outerHTML.replace(/ cr-fade-in"/g, '"');
          });
        }
        row._rowKey = key;
        row._source = source;
      }
      if (row !== cursor) thread.insertBefore(row, cursor);
      while (cursor && cursor.dataset.exiting) cursor = cursor.nextElementSibling;
      cursor = row.nextElementSibling;
    }
    while (cursor) {
      const next = cursor.nextElementSibling;
      if (!cursor.dataset.exiting) {
        if (motion() && !compactWatch && cursor.matches?.('.ba-tool, .ba-activity, .ba-tool-wrap, .ba-thinking-detail')) {
          const exiting = cursor;
          exiting.dataset.exiting = 'true';
          setTimeout(() => exiting.remove(), 260);
        } else {
          cursor.remove();
        }
      }
      cursor = next;
    }
    pinToBottom(thread, scrollState);
  }

  // Mirrors blora-types::im_sender (FNV-1a over Unicode code points, 5 palette slots).
  function imSenderColorSlot(name) {
    let hash = 2166136261 >>> 0;
    for (const ch of String(name || '').trim()) {
      hash ^= ch.codePointAt(0);
      hash = Math.imul(hash, 16777619) >>> 0;
    }
    return hash % 5;
  }

  function stripGroupTimeline(text) {
    return String(text || '').replace(/<group-timeline>[\s\S]*?<\/group-timeline>\s*/g, '').trimStart();
  }

  function parseImSenderSegments(text) {
    const OPEN = '<im-meta>';
    const CLOSE = '</im-meta>';
    let rest = stripGroupTimeline(text).replace(/^\s+/, '');
    if (!rest.startsWith(OPEN)) return null;
    const out = [];
    while (rest.startsWith(OPEN)) {
      const afterOpen = rest.slice(OPEN.length);
      const closeAt = afterOpen.indexOf(CLOSE);
      if (closeAt < 0 || closeAt > 8192) return null;
      let meta = null;
      try { meta = JSON.parse(afterOpen.slice(0, closeAt)); } catch (_) { return null; }
      if (!meta || typeof meta !== 'object') return null;
      const name = String(meta.name || '').trim();
      const id = String(meta.id || '').trim();
      if (!name && !id) return null;
      const bodyAndMore = afterOpen.slice(closeAt + CLOSE.length).replace(/\s+$/, '');
      let nextIdx = -1;
      let searchFrom = 0;
      while (searchFrom <= bodyAndMore.length) {
        const found = bodyAndMore.indexOf(OPEN, searchFrom);
        if (found < 0) break;
        const before = bodyAndMore.slice(0, found);
        const nl = before.lastIndexOf('\n');
        const sinceNl = nl >= 0 ? before.slice(nl + 1) : before;
        if (/^[ \t]*$/.test(sinceNl)) { nextIdx = found; break; }
        searchFrom = found + OPEN.length;
      }
      const body = (nextIdx >= 0 ? bodyAndMore.slice(0, nextIdx) : bodyAndMore).trim();
      const label = name || id;
      out.push({ name: label, id, body, colorSlot: imSenderColorSlot(meta.name || label) });
      rest = nextIdx >= 0 ? bodyAndMore.slice(nextIdx).replace(/^\s+/, '') : '';
    }
    return out.length && !rest ? out : null;
  }

  function imSenderSegmentsHtml(segments, escapeHtml) {
    return segments.map(seg => {
      const initial = Array.from(seg.name)[0] || '·';
      return '<div class="ba-im-segment">'
        + `<div class="ba-im-sender ba-im-c${seg.colorSlot}"><span class="ba-im-avatar" aria-hidden="true">${escapeHtml(initial)}</span>`
        + `<span class="ba-im-name">${escapeHtml(seg.name)}</span></div>`
        + `<div class="ba-im-body">${escapeHtml(seg.body).replace(/\n/g, '<br>')}</div></div>`;
    }).join('');
  }

  const page = {
    bloraStar,
    localContextVersion: 0,
    mode: 'chat',
    admin: false,
    models: [],
    thinking: {},
    conversations: [],
    images: [],
    threads: [],
    messages: [],
    activeId: null,
    pendingApproval: null,
    draftAttachments: [],
    threadAttachments: [],
    uploads: 0,
    streaming: false,
    abort: null,
    bound: false,
    connectors: [],
    runLocation: 'local',
    connectorId: 'local',
    localThreadId: null,
    localRequestId: null,
    localEventAbort: null,
    localAssistant: '',
    localApprovals: [],
    localInputs: [],
    pendingUserEchoes: [],
    localRecap: null,
    localPlan: null,
    _planSignature: '',
    workspaces: [],
    selectedWorkspaceId: null,
    agentMode: 'code',
    localInterrupted: null,
    localReviewReady: false,
    localReplacementRequestId: null,
    localRecoveryPendingReplacementRequestId: null,
    localRecoveryReviewedAt: null,
    localRecoveryGuidance: null,
    localPermission: 'auto',
    localStopped: false,
    currentRunId: null,
    currentRequestId: null,
    localSequence: 0,
    crRunRequestId: null,
    confirmedBypassFor: null,
    optionsOpen: false,
    questionPages: {},
    starTimer: null,
    starTick: 0,
    _newApprovals: new Set(),
    _newInputs: new Set(),
    _shareOffered: new Set(),
    _shareAnswered: new Set(),
    _watchExpandedRows: new Set(),
    _pendingRefresh: null,
    daemonCloseTimer: null,

    mountBloraLoader(icon, active) {
      if (!icon) return;
      if (icon._loaderRaf && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(icon._loaderRaf);
        icon._loaderRaf = null;
      }
      if (!active || !BA_LOADER_SHAPES.length) return;
      let idx = 0;
      let phase = 0;
      let lastNow = 0;
      icon.innerHTML = BA_LOADER_SHAPES[0];
      if (!motion()) {
        icon.style.transform = 'scale(1)';
        icon.style.opacity = '1';
        return;
      }
      const easeOutBack = (t) => {
        const c1 = 1.70158;
        const c3 = c1 + 1;
        return 1 + c3 * ((t - 1) ** 3) + c1 * ((t - 1) ** 2);
      };
      const tick = (now) => {
        if (icon.hidden || !icon.isConnected) {
          icon._loaderRaf = null;
          return;
        }
        if (!lastNow) lastNow = now;
        const dt = Math.min(64, now - lastNow);
        lastNow = now;
        phase += dt / BA_LOADER_INTERVAL;
        if (phase >= 1) {
          // Advance modulo the shape count and touch the DOM once per frame even
          // when a backgrounded tab wakes up and several intervals elapsed.
          const steps = Math.floor(phase);
          phase -= steps;
          idx = (idx + steps) % BA_LOADER_SHAPES.length;
          icon.innerHTML = BA_LOADER_SHAPES[idx];
        }
        const local = phase * BA_LOADER_INTERVAL;
        const enterEnd = BA_LOADER_INTERVAL * 0.473;
        const holdEnd = enterEnd + BA_LOADER_INTERVAL * 0.255;
        let scale;
        let op;
        if (local < enterEnd) {
          const p = local / enterEnd;
          scale = easeOutBack(p);
          op = Math.min(1, p * 3);
        } else if (local < holdEnd) {
          scale = 1;
          op = 1;
        } else {
          const e = (local - holdEnd) / (BA_LOADER_INTERVAL - holdEnd);
          scale = 1 - e * e * e;
          op = 1 - e * e;
        }
        icon.style.transform = `scale(${scale.toFixed(4)})`;
        icon.style.opacity = op.toFixed(3);
        if (typeof requestAnimationFrame === 'function') icon._loaderRaf = requestAnimationFrame(tick);
      };
      if (typeof requestAnimationFrame === 'function') icon._loaderRaf = requestAnimationFrame(tick);
    },

    setLoading(active, label) {
      const loader = document.getElementById('baLoader');
      const icon = document.getElementById('baLoaderIcon');
      const textEl = document.getElementById('baLoaderText');
      if (!loader) return;
      if (textEl && label) textEl.textContent = label;
      loader.hidden = !active;
      this.mountBloraLoader(icon, active);
    },

    async open(mode) {
      const pending = this._openPromise || (this._openPromise = (async () => {
        this.admin = window.app?.user?.isAdmin === true;
        this.mode = 'chat';
        if (!this.admin && /\/manage$/.test(location.hash) && window.app?._writeConsoleHash) {
          window.app._writeConsoleHash('bloraAgent', { agentMode: 'chat' });
        }
        this.bind();
        this.syncUserAvatar();
        this.applyModeChrome();
        this.syncComposerState();
        this.setLoading(true, t('正在加载…'));
        try {
          await Promise.all([this.loadModels(), this.loadBalance(), this.loadThinking(), this.loadConnectors()]);
          this.restoreRunLocation();
          try {
            const savedMode = localStorage.getItem('baAgentMode');
            if (['code', 'work', 'agent', 'group'].includes(savedMode)) this.agentMode = savedMode;
          } catch (_) {}
          this.applyModeChrome();
          await this.loadWorkspaces();
          this.renderAgentMode();
          await this.loadHistory();
          if (this.agentMode === 'group' && window.BloraGroup && typeof window.BloraGroup.open === 'function') {
            await window.BloraGroup.open();
          }
          if (this.activeId) await this.loadLocalThread(this.activeId);
          else {
            await this.loadNewSessionDefaults();
            this.applyNewSessionDefaultsToComposer();
            this.renderThread();
          }
        } finally {
          this.setLoading(false);
          this.syncComposerState();
          this._openPromise = null;
        }
      })());
      await pending;
    },

    bind() {
      if (this.bound) return;
      this.bound = true;
      if (typeof window !== 'undefined' && !window.__baNewSessionDefaultsBound) {
        window.__baNewSessionDefaultsBound = true;
        window.addEventListener('ba:new-session-defaults', event => {
          const detail = event.detail || {};
          const prefs = {
            new_session_mode: detail.mode || '',
            new_session_permission_mode: detail.permission || '',
            new_session_provider: detail.provider || '',
            new_session_model: detail.model || '',
          };
          this._newSessionDefaults = prefs;
          if (!this.activeId && !this.localThreadId && !(this.messages && this.messages.length)) {
            this.applyNewSessionDefaultsToComposer(prefs);
          }
        });
      }
      this.installOptionsToggle();
      this.installPermissionSelect();
      this.installLocalContextControls();
      document.getElementById('baRecap')?.addEventListener('change', event => {
        this.recapOverride = event.target.checked;
        this.saveRecapChoice();
      });
      document.getElementById('baComposer')?.addEventListener('submit', (event) => {
        event.preventDefault();
        this.send();
      });
      document.getElementById('baInput')?.addEventListener('keydown', (event) => {
        if (this.handleSlashMenuKey(event)) {
          event.preventDefault();
          event.stopImmediatePropagation();
          return;
        }
      });
      document.getElementById('baInput')?.addEventListener('focus', () => this.syncSlashMenu());
      document.getElementById('baInput')?.addEventListener('blur', () => {
        setTimeout(() => this.syncSlashMenu(), 120);
      });
      document.getElementById('baInput')?.addEventListener('keydown', (event) => {
        if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
          event.preventDefault();
          this.send();
        }
      });
      document.getElementById('baStop')?.addEventListener('click', () => this.stopCurrentRun());
      document.getElementById('baRunLocation')?.addEventListener('change', () => this.selectRunLocation('local:local'));
      document.getElementById('baNew')?.addEventListener('click', () => { this.toggleHistory(false); this.startNew(); });
      document.getElementById('baHistoryBack')?.addEventListener('click', () => {
        if (window.BloraSettings?.isOpen?.()) {
          window.BloraSettings.close();
          return;
        }
        if (window.BloraGroup?.isOpen?.()) {
          window.BloraGroup.close();
          return;
        }
        this.toggleHistory(false);
        if (!watchLayout && window.innerWidth <= 640) {
          document.getElementById('mobileBackBtn')?.click();
        }
      });
      document.getElementById('baHistoryClose')?.addEventListener('click', () => this.toggleHistory(false));
      document.getElementById('baSidebarBack')?.addEventListener('click', () => {
        if (window.BloraSettings?.isOpen?.()) {
          window.BloraSettings.close();
          return;
        }
        if (window.BloraGroup?.isOpen?.()) {
          window.BloraGroup.close();
          return;
        }
        this.toggleHistory(false);
      });
      window.addEventListener('ba:group-changed', () => this.renderSidebar());
      window.addEventListener('ba:settings-changed', () => this.renderSidebar());
      document.getElementById('baPickModel')?.addEventListener('click', () => this.openModelLibrary());
      document.querySelector('#bloraAgentPage .chat-identity')?.addEventListener('click', () => this.toggleContextPanel());
      document.getElementById('baInput')?.addEventListener('input', ({ target }) => {
        this.syncComposerState();
        this.syncSlashMenu();
        target.style.height = 'auto';
        target.style.height = `${target.scrollHeight + 2}px`;
      });
      const tools = document.getElementById('chat-tools');
      tools.addEventListener("beforetoggle", event => {
        if (event.newState !== "open") return;
        const rect = document.querySelector(".chat-plus").getBoundingClientRect();
        tools.style.left = `${Math.max(8, rect.left - 6)}px`;
        tools.style.bottom = `${innerHeight - rect.top + 8}px`;
        tools.style.maxHeight = `${Math.max(100, rect.top - 20)}px`;
      });
      tools.addEventListener("click", event => {
        const button = event.target.closest("button");
        if (!button) return;
        tools.hidePopover();
        if (button.hasAttribute('data-open-context')) {
          this.toggleContextPanel(true);
          return;
        }
        if (button.hasAttribute('data-open-connect')) {
          this.openConnectCenter();
          return;
        }
        if (button.dataset.pick) {
          const picker = document.createElement("input");
          picker.type = "file";
          picker.accept = "image/png,image/jpeg,image/webp,image/gif";
          if (button.dataset.pick === "camera") picker.setAttribute("capture", "environment");
          else picker.multiple = true;
          picker.onchange = () => this.uploadFiles(picker.files);
          picker.click();
        }
      });
      document.getElementById('baContextBtn')?.addEventListener('click', () => this.toggleContextPanel());
      document.querySelector('[data-ba-context-close]')?.addEventListener('click', () => this.toggleContextPanel(false));
      const logsButton = document.querySelector('[data-ba-open-logs]');
      if (logsButton && hasDesktopBridge()) {
        logsButton.hidden = false;
        logsButton.addEventListener('click', () => this.openDesktopLogs());
      }
      document.addEventListener('click', (event) => {
        const bubbleMenu = document.getElementById('baBubbleMenu');
        if (bubbleMenu && !bubbleMenu.hidden && !event.target.closest('#baBubbleMenu')) {
          this.hideBubbleMenu();
        }
        const historyMenu = document.getElementById('baHistoryMenu');
        if (historyMenu && !historyMenu.hidden && !event.target.closest('#baHistoryMenu')) {
          this.hideHistoryMenu();
        }
        const panel = document.getElementById('baContextPanel');
        if (!panel || panel.hidden) return;
        if (event.target.closest('#baContextPanel')
          || event.target.closest('#baContextBtn')
          || event.target.closest('.chat-identity')
          || event.target.closest('[data-open-context]')) return;
        this.toggleContextPanel(false);
      });
      document.addEventListener('keydown', (event) => {
        if (event.key === 'Escape') {
          this.toggleContextPanel(false);
          this.hideBubbleMenu();
          this.hideHistoryMenu();
        }
      });
      document.getElementById('baThread')?.addEventListener('contextmenu', (event) => this.openBubbleMenu(event));
      document.getElementById('baThread')?.addEventListener('scroll', () => this.hideBubbleMenu(), { passive: true });
      document.getElementById('baBubbleMenu')?.addEventListener('click', (event) => {
        const btn = event.target.closest('[data-bubble-action]');
        if (btn) this.runBubbleAction(btn.dataset.bubbleAction);
      });
      document.getElementById('baHistoryList')?.addEventListener('contextmenu', (event) => this.openHistoryMenu(event));
      document.getElementById('baHistoryList')?.addEventListener('scroll', () => this.hideHistoryMenu(), { passive: true });
      document.getElementById('baHistoryMenu')?.addEventListener('click', (event) => {
        const btn = event.target.closest('[data-history-action]');
        if (btn) this.runHistoryAction(btn.dataset.historyAction);
      });
      document.getElementById('baHistoryToggle')?.addEventListener('click', () => this.toggleHistory(true));
      document.getElementById('baOverlay')?.addEventListener('click', () => this.toggleHistory(false));
      document.getElementById('baTemperature')?.addEventListener('input', (event) => {
        const label = document.getElementById('baTempVal');
        if (label) label.textContent = Number(event.target.value).toFixed(1);
      });
      document.getElementById('baModelPicker')?.addEventListener('click', () => this.openModelLibrary());
      document.getElementById('baThread')?.addEventListener('click', (event) => {
        const loadMore = event.target.closest('[data-thread-load-more]');
        if (loadMore) {
          this._loadMoreThreadHistory(document.getElementById('baThread'));
          return;
        }
        const loadNewer = event.target.closest('[data-thread-load-newer]');
        if (loadNewer) {
          this._loadLatestThreadHistory(document.getElementById('baThread'));
          return;
        }
        const watchExpand = event.target.closest('[data-watch-expand]');
        if (watchExpand) {
          const key = watchExpand.dataset.watchExpand || '';
          if (!key) return;
          if (this._watchExpandedRows.has(key)) this._watchExpandedRows.delete(key);
          else this._watchExpandedRows.add(key);
          this._invalidateMessageRenderCache();
          this.renderThread(true, { preserveScroll: true });
          return;
        }
        const pageButton = event.target.closest('[data-question-prev], [data-question-next]');
        if (pageButton) {
          const card = pageButton.closest('[data-input-card]');
          if (card) this.moveQuestion(card.dataset.inputCard, pageButton.hasAttribute('data-question-prev') ? -1 : 1);
          return;
        }
        const localApproval = event.target.closest('[data-local-approval]');
        if (localApproval) {
          this.decideLocalApproval(localApproval.dataset.localApproval, localApproval.dataset.runId, localApproval.dataset.decision === 'allow');
          return;
        }
        const localInput = event.target.closest('[data-local-input]');
        if (localInput) {
          this.answerLocalInput(localInput.dataset.localInput, localInput.dataset.runId);
          return;
        }
        const localRecapResume = event.target.closest('[data-local-recap-resume]');
        if (localRecapResume) {
          document.getElementById('baInput')?.focus();
          return;
        }
        const localReview = event.target.closest('[data-local-review]');
        if (localReview) {
          this.reviewLocalRun(localReview.dataset.localReview);
          return;
        }
        const shareReport = event.target.closest('[data-share-report]');
        if (shareReport) {
          this.submitErrorShare(shareReport.dataset.shareReport, shareReport.closest('[data-share-ask]'));
          return;
        }
        const shareDismiss = event.target.closest('[data-share-dismiss]');
        if (shareDismiss) {
          const callId = shareDismiss.dataset.shareDismiss;
          this._shareAnswered.add(callId);
          const shareMessage = this.messages.find(item => item.role === 'tool' && (item._shareKey === callId || String(item.tool_call_id || '') === callId));
          if (shareMessage) shareMessage._shareOffer = false;
          this.renderThread();
          return;
        }
        const button = event.target.closest('[data-decision]');
        if (!button || !this.pendingApproval) return;
        this.decide(this.pendingApproval.approval_id, button.dataset.decision);
      });
      document.getElementById('baAttachBtn')?.addEventListener('click', () => {
        document.getElementById('baAttachInput')?.click();
      });
      document.getElementById('baAttachInput')?.addEventListener('change', (event) => {
        this.uploadFiles(event.target.files);
        event.target.value = '';
      });
      document.getElementById('baLinkBtn')?.addEventListener('click', () => this.openLinkDialog());
      document.getElementById('baComposer')?.addEventListener('dragover', (event) => {
        if (this.mode !== 'manage' && this.mode !== 'chat') return;
        event.preventDefault();
        event.dataTransfer.dropEffect = 'copy';
      });
      document.getElementById('baComposer')?.addEventListener('drop', (event) => {
        if (this.mode !== 'manage' && this.mode !== 'chat') return;
        event.preventDefault();
        if (event.dataTransfer?.files?.length) this.uploadFiles(event.dataTransfer.files);
      });
      document.getElementById('baInput')?.addEventListener('paste', (event) => {
        if (this.mode !== 'manage' && this.mode !== 'chat') return;
        const files = event.clipboardData?.files;
        if (files?.length) {
          event.preventDefault();
          this.uploadFiles(files);
        }
      });
      document.getElementById('baThread')?.addEventListener('click', (event) => {
        const button = event.target.closest('[data-reference-attachment]');
        if (!button) return;
        this.referenceAttachment(button.dataset.referenceAttachment);
      });
      document.getElementById('baAttachments')?.addEventListener('click', (event) => {
        const button = event.target.closest('[data-remove-attachment]');
        if (!button) return;
        this.removeAttachment(button.dataset.removeAttachment);
      });
    },

    installOptionsToggle() {
      const top = document.querySelector('.blora-agent-page .ba-top');
      if (!top || document.getElementById('baOptionsToggle')) return;
      const button = document.createElement('button');
      button.type = 'button';
      button.id = 'baOptionsToggle';
      button.className = 'blora-button';
      button.dataset.variant = 'ghost';
      button.dataset.size = 'icon';
      button.title = t('选项');
      button.setAttribute('aria-label', t('选项'));
      button.setAttribute('aria-expanded', 'false');
      button.textContent = t('选项');
      const icon = document.createElement('span');
      icon.setAttribute('data-fluent-icon', 'options-20-regular');
      icon.setAttribute('data-fluent-size', '20');
      icon.setAttribute('aria-hidden', 'true');
      button.appendChild(icon);
      button.addEventListener('click', () => {
        this.optionsOpen = !this.optionsOpen;
        this.applyModeChrome();
      });
      top.appendChild(button);
    },

    toggleContextPanel(open) {
      const panel = document.getElementById('baContextPanel');
      const button = document.getElementById('baContextBtn');
      if (!panel) return;
      const next = open === undefined ? panel.hidden : !!open;
      panel.hidden = !next;
      button?.setAttribute('aria-expanded', String(next));
      if (!next) return;
      this.renderContextSummary();
      const page = panel.offsetParent;
      if (!page) return;
      const anchor = (button && button.getClientRects().length ? button : document.querySelector('.blora-agent-page .chat-identity'));
      if (!anchor) return;
      const pageRect = page.getBoundingClientRect();
      const anchorRect = anchor.getBoundingClientRect();
      const maxLeft = Math.max(0, pageRect.width - panel.offsetWidth);
      const left = Math.min(Math.max(0, anchorRect.left - pageRect.left), maxLeft);
      panel.style.left = `${Math.round(left)}px`;
      panel.style.top = `${Math.round(Math.max(0, anchorRect.bottom - pageRect.top + 8))}px`;
    },

    renderContextSummary() {
      const label = document.getElementById('baContextSummary');
      const button = document.getElementById('baContextBtn');
      if (!label) return;
      const connector = this.connectorById(this.connectorId);
      const workspace = (this.workspaces || []).find(item => item.id === this.selectedWorkspaceId);
      const mode = { code: 'Code', work: 'Work', agent: 'Agent', group: 'Group' }[this.agentMode] || 'Code';
      const workspaceName = workspace?.name || t('默认项目');
      label.removeAttribute('data-i18n');
      label.textContent = `${workspaceName} · ${mode}`;
      if (button) {
        button.removeAttribute('data-i18n-title');
        button.title = `${connector?.name || t('本机电脑')} · ${workspace?.path || t('默认项目')} · ${mode}`;
      }
    },

    installPermissionSelect() {
      const host = document.getElementById('baPermissionHost');
      if (!host || document.getElementById('baPermission')) return;
      const select = document.createElement('blora-select');
      select.id = 'baPermission';
      select.setAttribute('aria-label', t('运行权限'));
      select.setAttribute('title', t('运行权限'));
      [
        ['auto', t('自动模式')],
        ['acceptEdits', t('允许编辑')],
        ['default', t('默认确认')],
        ['plan', t('计划（只读）')],
        ['bypassPermissions', t('全自动')],
      ].forEach(([value, label]) => {
        const option = document.createElement('blora-option');
        option.setAttribute('value', value);
        option.textContent = label;
        select.appendChild(option);
      });
      select.value = 'auto';
      select.addEventListener('change', async (event) => {
        const value = this._permissionAlias(event.currentTarget.value);
        const previous = this.localPermission || 'auto';
        const previousBypass = this.confirmedBypassFor;
        const restore = () => {
          event.currentTarget.value = previous;
          select.value = previous;
          this.localPermission = previous;
        };
        if (value === 'bypassPermissions') {
          if (!this.localThreadId) return restore();
          const confirmed = typeof Dialog !== 'undefined'
            ? await Dialog.confirm(t('开启全部允许'), t('开启后将跳过所有审批，包括有风险的操作。确认仅在当前会话有效。'), {
              danger: true, confirmText: t('开启全部允许'),
            })
            : false;
          if (!confirmed) {
            restore();
            return;
          }
          this.confirmedBypassFor = this.localThreadId;
        } else {
          this.confirmedBypassFor = null;
        }
        const persisted = await this.persistLocalPermission(value);
        if (!persisted) {
          this.confirmedBypassFor = previousBypass;
          restore();
          return;
        }
        this.syncLocalPermission(value);
      });
      host.appendChild(select);
    },

    _permissionAlias(value) {
      const raw = String(value || '').trim();
      const key = raw.toLowerCase();
      const map = {
        auto: 'auto', reviewed: 'auto',
        default: 'default', ask: 'default', normal: 'default', confirm: 'default',
        plan: 'plan', 'read-only': 'plan', readonly: 'plan', ro: 'plan',
        acceptedits: 'acceptEdits', 'auto-edit': 'acceptEdits', autoedit: 'acceptEdits',
        edit: 'acceptEdits', 'accept-edits': 'acceptEdits', edits: 'acceptEdits',
        bypasspermissions: 'bypassPermissions', yolo: 'bypassPermissions', bypass: 'bypassPermissions',
        'full-access': 'bypassPermissions', 'always-approve': 'bypassPermissions', yes: 'bypassPermissions',
      };
      return map[key] || map[raw] || 'auto';
    },

    async persistLocalPermission(value) {
      const permission = this._permissionAlias(value);
      if (this.mode !== 'chat' || this.runLocation !== 'local' || !this.localThreadId) return false;
      const connector = this.connectorById(this.connectorId);
      if (!connector?.online) return false;
      try {
        const confirmed = permission === 'bypassPermissions' && this.confirmedBypassFor === this.localThreadId;
        const response = await fetch(`/api/connectors/threads/${this.localThreadId}/permission`, {
          method: 'POST', credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify({ permission_mode: permission, ...(confirmed ? { confirmed: true } : {}) }),
        });
        if (!response.ok) {
          const data = await response.json().catch(() => ({}));
          throw new Error(data.error || t('设置运行权限失败'));
        }
        return true;
      } catch (error) {
        this.appendError(error.message || t('设置运行权限失败'));
        return false;
      }
    },

    selectedPermission() {
      return this._permissionAlias(this.localPermission || document.getElementById('baPermission')?.value || 'auto');
    },

    syncLocalPermission(value) {
      const permission = this._permissionAlias(value || 'auto');
      this.localPermission = permission;
      const select = document.getElementById('baPermission');
      if (select) select.value = permission;
      return permission;
    },

    clearLocalRecovery() {
      this.localInterrupted = null;
      this.localReviewReady = false;
      this.localReplacementRequestId = null;
      this.localRecoveryPendingReplacementRequestId = null;
      this.localRecoveryReviewedAt = null;
      this.localRecoveryGuidance = null;
    },

    applyLocalRecovery(source = {}) {
      const latest = source.latestRun || source.latest || null;
      const recovery = source.recovery || null;
      const interrupted = source.interrupted === true
        || source.interruptedRequestId
        || latest?.status === 'interrupted';
      if (!interrupted) {
        this.clearLocalRecovery();
        if (source.permissionMode !== undefined) this.syncLocalPermission(source.permissionMode);
        return;
      }
      this.localInterrupted = source.interruptedRequestId
        || recovery?.requestId
        || latest?.request_id
        || latest?.requestId
        || this.localInterrupted
        || null;
      this.localReviewReady = !!(source.reviewReady
        || recovery?.confirmedReplacementRequestId
        || recovery?.confirmedReplacementId
        || latest?.reviewed_at
        || latest?.reviewedAt
        || source.reviewedAt);
      this.localReplacementRequestId = recovery?.confirmedReplacementRequestId
        || recovery?.confirmedReplacementId
        || source.replacementRequestId
        || (latest?.reviewed_at || latest?.reviewedAt
          ? latest?.recovery_replacement_request_id || latest?.recoveryReplacementRequestId : null)
        || null;
      this.localRecoveryPendingReplacementRequestId = source.pendingReplacementRequestId
        || recovery?.pendingReplacementRequestId
        || recovery?.pendingReplacementId
        || latest?.recovery_pending_replacement_request_id
        || latest?.recoveryPendingReplacementRequestId
        || null;
      this.localRecoveryReviewedAt = source.reviewedAt
        || recovery?.reviewedAt
        || latest?.reviewed_at
        || latest?.reviewedAt
        || null;
      this.localRecoveryGuidance = source.recoveryGuidance
        || source.recovery_guidance
        || recovery?.guidance
        || latest?.recovery_guidance
        || this.localRecoveryGuidance
        || null;
    },

    installLocalContextControls() {
      const host = document.getElementById('baLocalContext');
      if (!host || document.getElementById('baWorkspace')) return;
      const workspaceGroup = document.createElement('div');
      workspaceGroup.className = 'ba-run-location';
      workspaceGroup.id = 'baWorkspaceGroup';
      const label = document.createElement('span');
      label.className = 'ba-run-location__label';
      label.textContent = t('项目');
      const select = document.createElement('blora-select');
      select.id = 'baWorkspace';
      select.setAttribute('aria-label', t('项目'));
      select.addEventListener('change', (event) => {
        this.selectedWorkspaceId = event.currentTarget.value || null;
        try {
          if (this.connectorId) localStorage.setItem(`baWorkspace:${this.connectorId}`, this.selectedWorkspaceId || '');
        } catch (_) {}
        this.renderContextSummary();
      });
      const add = document.createElement('button');
      add.type = 'button';
      add.id = 'baWorkspaceAdd';
      add.className = 'blora-button';
      add.dataset.variant = 'ghost';
      add.dataset.size = 'icon';
      add.title = t('添加项目');
      add.setAttribute('aria-label', t('添加项目'));
      const addIcon = document.createElement('span');
      addIcon.setAttribute('data-fluent-icon', 'add-20-regular');
      addIcon.setAttribute('data-fluent-size', '20');
      addIcon.setAttribute('aria-hidden', 'true');
      add.appendChild(addIcon);
      add.addEventListener('click', () => this.openWorkspaceDialog());
      workspaceGroup.append(label, select, add);

      const modeGroup = document.createElement('div');
      modeGroup.className = 'ba-run-location';
      modeGroup.id = 'baAgentModeGroup';
      const modeLabel = document.createElement('span');
      modeLabel.className = 'ba-run-location__label';
      modeLabel.textContent = t('模式');
      const modeSelect = document.createElement('blora-select');
      modeSelect.id = 'baAgentMode';
      modeSelect.setAttribute('aria-label', t('智能体模式'));
      [['code', 'Code'], ['work', 'Work'], ['agent', 'Agent']].forEach(([value, text]) => {
        const option = document.createElement('blora-option');
        option.setAttribute('value', value);
        option.textContent = text;
        modeSelect.appendChild(option);
      });
      modeSelect.value = this.agentMode;
      modeSelect.addEventListener('change', (event) => this.selectAgentMode(event.currentTarget.value));
      modeGroup.append(modeLabel, modeSelect);

      const anchor = document.getElementById('baPermissionGroup');
      host.insertBefore(workspaceGroup, anchor || null);
      host.insertBefore(modeGroup, anchor || null);
      this.renderContextSummary();
    },

    async loadWorkspaces() {
      const select = document.getElementById('baWorkspace');
      if (!select) return;
      const connector = this.connectorById(this.connectorId);
      if (this.runLocation !== 'local' || !connector || !connector.online) {
        this.workspaces = [];
        select.replaceChildren();
        const option = document.createElement('blora-option');
        option.setAttribute('value', '');
        option.textContent = t('默认项目');
        select.appendChild(option);
        select.value = '';
        this.renderContextSummary();
        return;
      }
      try {
        const response = await fetch(`/api/connectors/${encodeURIComponent(connector.id)}/workspaces`, { credentials: 'same-origin' });
        const data = response.ok ? await response.json() : {};
        this.workspaces = Array.isArray(data.workspaces) ? data.workspaces : [];
      } catch (_) { this.workspaces = []; }
      const previous = this.selectedWorkspaceId || (() => {
        try { return localStorage.getItem(`baWorkspace:${connector.id}`) || null; } catch (_) { return null; }
      })();
      select.replaceChildren();
      if (!this.workspaces.length) {
        const option = document.createElement('blora-option');
        option.setAttribute('value', '');
        option.textContent = t('默认项目');
        select.appendChild(option);
        this.selectedWorkspaceId = '';
        select.value = '';
        this.renderContextSummary();
        return;
      }
      this.workspaces.forEach(workspace => {
        const option = document.createElement('blora-option');
        option.setAttribute('value', workspace.id);
        option.textContent = workspace.name || workspace.path;
        option.title = workspace.path || '';
        select.appendChild(option);
      });
      const values = new Set(this.workspaces.map(workspace => workspace.id));
      let next = previous && values.has(previous) ? previous : '';
      if (!next) {
        // Follow the daemon's startup workspace so the picker names the same
        // project the TUI shows instead of an anonymous "default" entry.
        const fallback = this.workspaces.find(workspace => workspace.default === true) || this.workspaces[0];
        next = fallback?.id || '';
      }
      this.selectedWorkspaceId = next;
      select.value = next;
      this.renderContextSummary();
    },

    renderWorkspaceSelection() {
      const select = document.getElementById('baWorkspace');
      if (select) select.value = this.selectedWorkspaceId || '';
      this.renderContextSummary();
    },

    renderAgentMode() {
      const select = document.getElementById('baAgentMode');
      if (select) select.value = this.agentMode;
      this.renderContextSummary();
    },

    async selectAgentMode(mode) {
      const next = ['code', 'work', 'agent'].includes(mode) ? mode : 'code';
      const previous = this.agentMode;
      this.agentMode = next;
      this.renderAgentMode();
      this.renderSidebar();
      try { localStorage.setItem('baAgentMode', next); } catch (_) {}
      if (this.mode !== 'chat' || this.runLocation !== 'local' || !this.localThreadId) return;
      const connector = this.connectorById(this.connectorId);
      if (!connector?.online) return;
      try {
        const response = await fetch(`/api/connectors/threads/${this.localThreadId}/mode`, {
          method: 'POST', credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify({ mode: next }),
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('切换模式失败'));
      } catch (error) {
        this.agentMode = previous;
        this.renderAgentMode();
        this.renderSidebar();
        this.appendError(error.message);
      }
    },

    openWorkspaceDialog() {
      const connector = this.connectorById(this.connectorId);
      if (this.runLocation !== 'local' || !connector?.online) return this.appendError(t('所选连接器当前离线'));
      if (hasDesktopBridge()) return this.openNativeWorkspaceDialog(connector);
      if (typeof Dialog === 'undefined') return;
      this.openBrowserWorkspaceDialog(connector);
    },

    async openNativeWorkspaceDialog(connector) {
      let path = null;
      try {
        path = await desktopInvoke('select_directory');
      } catch (error) {
        this.appendError(error?.message || error || t('选择文件夹失败'));
        return;
      }
      if (!path) return;
      try {
        const response = await fetch(`/api/connectors/${encodeURIComponent(connector.id)}/workspaces`, {
          method: 'POST', credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify({ path }),
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('添加项目失败'));
        await this.loadWorkspaces();
        if (data.id) {
          this.selectedWorkspaceId = data.id;
          this.renderWorkspaceSelection();
          try { localStorage.setItem(`baWorkspace:${connector.id}`, data.id); } catch (_) {}
        }
      } catch (error) {
        this.appendError(error?.message || error || t('添加项目失败'));
      }
    },

    openBrowserWorkspaceDialog(connector) {
      const modal = Dialog.showModal({
        title: t('添加项目'),
        width: 640,
        content: `<div class="ba-folder-picker">`
          + `<div class="ba-folder-picker__path" id="baWorkspacePath" role="status" aria-live="polite">${Dom.escapeHtml(t('正在读取文件夹...'))}</div>`
          + `<div class="ba-folder-picker__list" id="baWorkspaceList" role="listbox" aria-label="${Dom.escapeHtml(t('文件夹'))}"></div>`
          + `<p class="ba-question__hint" id="baWorkspaceHint"></p>`
          + '</div>',
        footer: `<button type="button" class="blora-button" data-variant="outline" data-workspace-cancel>${Dom.escapeHtml(t('取消'))}</button>`
          + `<button type="button" class="blora-button" data-variant="primary" data-workspace-save disabled>${Dom.escapeHtml(t('选择此文件夹'))}</button>`
      });
      const element = modal.element;
      const pathLabel = element.querySelector('#baWorkspacePath');
      const list = element.querySelector('#baWorkspaceList');
      const hint = element.querySelector('#baWorkspaceHint');
      const save = element.querySelector('[data-workspace-save]');
      let current = null;
      let browseSeq = 0;
      element.querySelector('[data-workspace-cancel]')?.addEventListener('click', () => element.close('cancel'));

      const showMessage = (text, tone) => {
        const message = document.createElement('p');
        message.className = 'ba-folder-picker__empty';
        if (tone) message.dataset.tone = tone;
        message.textContent = text;
        list.replaceChildren(message);
      };

      const load = async (path) => {
        const seq = ++browseSeq;
        save.disabled = true;
        current = null;
        showMessage(t('正在读取文件夹...'));
        try {
          const query = path ? `?path=${encodeURIComponent(path)}` : '';
          const response = await fetch(`/api/connectors/${encodeURIComponent(connector.id)}/workspaces/browse${query}`, { credentials: 'same-origin' });
          const data = await response.json().catch(() => ({}));
          if (seq !== browseSeq) return;
          if (!response.ok) throw new Error(data.error || t('读取文件夹失败'));
          current = data.path;
          pathLabel.textContent = data.path;
          hint.removeAttribute('data-tone');
          hint.textContent = Array.isArray(data.roots) && data.roots.length
            ? `${t('可选范围')}：${data.roots.join('、')}`
            : '';
          list.replaceChildren();
          const addRow = (label, target, icon, size) => {
            const row = document.createElement('button');
            row.type = 'button';
            row.className = 'ba-folder-picker__row';
            row.setAttribute('role', 'option');
            const iconEl = document.createElement('span');
            iconEl.setAttribute('data-fluent-icon', icon);
            iconEl.setAttribute('data-fluent-size', size);
            iconEl.setAttribute('aria-hidden', 'true');
            const name = document.createElement('span');
            name.className = 'ba-folder-picker__name';
            name.textContent = label;
            row.append(iconEl, name);
            row.addEventListener('click', () => load(target));
            list.appendChild(row);
          };
          if (data.parent) addRow(t('上级目录'), data.parent, 'arrow-up-16-regular', '18');
          const entries = Array.isArray(data.entries) ? data.entries : [];
          entries.forEach(entry => addRow(entry.name, entry.path, 'folder-20-regular', '18'));
          if (!data.parent && !entries.length) showMessage(t('没有子文件夹'));
          save.disabled = false;
        } catch (error) {
          if (seq !== browseSeq) return;
          current = null;
          pathLabel.textContent = '';
          showMessage(error.message, 'danger');
        }
      };

      save?.addEventListener('click', async () => {
        if (!current) return;
        save.disabled = true;
        try {
          const response = await fetch(`/api/connectors/${encodeURIComponent(connector.id)}/workspaces`, {
            method: 'POST', credentials: 'same-origin',
            headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
            body: JSON.stringify({ path: current }),
          });
          const data = await response.json().catch(() => ({}));
          if (!response.ok) throw new Error(data.error || t('添加项目失败'));
          element.close('added');
          await this.loadWorkspaces();
          if (data.id) {
            this.selectedWorkspaceId = data.id;
            this.renderWorkspaceSelection();
            try { localStorage.setItem(`baWorkspace:${connector.id}`, data.id); } catch (_) {}
          }
        } catch (error) {
          hint.textContent = error.message;
          hint.dataset.tone = 'danger';
          save.disabled = false;
        }
      });
      load('');
    },

    async openDesktopLogs() {
      try {
        await desktopInvoke('open_logs');
      } catch (error) {
        this.appendError(error?.message || error || t('打开日志失败'));
      }
    },

    applyModeChrome() {
      const chatOptions = document.getElementById('baChatOptions');
      const optionsToggle = document.getElementById('baOptionsToggle');
      const size = document.getElementById('baImageSize');
      const input = document.getElementById('baInput');
      const title = document.getElementById('baHistoryTitle');
      const attach = document.getElementById('baAttachBtn');
      const link = document.getElementById('baLinkBtn');
      const runLocation = document.getElementById('baRunLocationGroup');
      const permissionGroup = document.getElementById('baPermissionGroup');
      const localContext = document.getElementById('baLocalContext');
      const contextButton = document.getElementById('baContextBtn');
      const contextPanel = document.getElementById('baContextPanel');
      const balance = document.getElementById('baBalance');
      const connectorManage = document.getElementById('baConnectorManage');
      const daemonToggle = document.getElementById('baDaemonToggle');
      const daemonPanel = document.getElementById('baDaemonPanel');
      const connectorStatus = document.getElementById('baConnectorStatus');
      const local = this.runLocation === 'local';
      const showOptions = false;
      if (chatOptions) chatOptions.hidden = !showOptions;
      if (optionsToggle) {
        optionsToggle.hidden = true;
        optionsToggle.setAttribute('aria-expanded', String(showOptions));
        const optionsLabel = showOptions ? t('收起选项') : t('选项');
        optionsToggle.title = optionsLabel;
        optionsToggle.setAttribute('aria-label', optionsLabel);
        optionsToggle.dataset.active = showOptions ? 'true' : 'false';
      }
      if (contextButton) contextButton.hidden = this.mode !== 'chat';
      if (contextPanel && this.mode !== 'chat') {
        contextPanel.hidden = true;
        contextButton?.setAttribute('aria-expanded', 'false');
      }
      if (runLocation) runLocation.hidden = true;
      if (localContext) localContext.hidden = this.mode !== 'chat' || !local;
      if (permissionGroup) permissionGroup.hidden = this.mode !== 'chat' || !local;
      if (balance) balance.hidden = true;
      if (connectorManage) connectorManage.hidden = true;
      if (daemonToggle) daemonToggle.hidden = true;
      if (daemonPanel) daemonPanel.hidden = true;
      if (connectorStatus) connectorStatus.hidden = true;
      if (size) size.hidden = true;
      const allowFiles = this.mode === 'chat';
      const photoActions = document.getElementById('baPhotoActions');
      if (photoActions) photoActions.hidden = !allowFiles;
      if (attach) attach.hidden = !allowFiles;
      if (link) link.hidden = true;
      if (input) {
        input.placeholder = t('发送消息');
      }
      if (title) title.textContent = t('本机会话');
      this.activeId = null;
      this.messages = [];
      this.pendingApproval = null;
      this.draftAttachments = [];
      this.threadAttachments = [];
      this.localContextVersion++;
      this.localThreadId = null;
      this.localSession = null;
      this.localRequestId = null;
      this.localEventAbort?.abort();
      this.localAssistant = '';
      this.localReasoning = '';
      this.currentRequestId = null;
      this.currentRunId = null;
      this.localApprovals = [];
      this.localInputs = [];
      this.localRecap = null;
      this.localPlan = null;
      this.recapOverride = null;
      this.pendingUserEchoes = [];
      this.clearLocalRecovery();
      this.syncLocalPermission('auto');
      this.localSequence = 0;
      this.confirmedBypassFor = null;
      this.setStreaming(false);
      this.renderConnectorStatus();
      this.renderAttachments();
      this.syncComposerState();
      this.renderContextSummary();
    },

    async csrfHeaders(extra = {}) {
      if (window.app && typeof window.app._csrfHeaders === 'function') {
        try { return await window.app._csrfHeaders(extra); } catch (_) { return extra; }
      }
      return extra;
    },

    syncComposerState() {
      const composer = document.getElementById('baComposer');
      const input = document.getElementById('baInput');
      const empty = !input || !input.value;
      if (input) input.dataset.empty = String(empty);
      if (!composer) return;
      composer.dataset.empty = String(empty);
      composer.dataset.hasAttachments = String(Boolean((this.draftAttachments || []).length || this.uploads > 0));
      composer.dataset.streaming = String(Boolean(this.streaming));
    },

    formatBytes(bytes) {
      const value = Number(bytes || 0);
      if (value < 1024) return `${value} B`;
      if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KiB`;
      return `${(value / 1024 / 1024).toFixed(1)} MiB`;
    },

    renderAttachments() {
      const host = document.getElementById('baAttachments');
      if (!host) {
        this.syncComposerState();
        return;
      }
      const items = this.draftAttachments || [];
      const uploading = this.uploads > 0
        ? `<span class="ba-attachment ba-attachment--uploading"><span class="ba-attachment__meta"><strong>${Dom.escapeHtml(t('上传中...'))}</strong><small>${this.uploads}</small></span></span>`
        : '';
      host.hidden = !items.length && !uploading;
      const kindLabel = { image: t('图片'), video: t('视频'), audio: t('音频') };
      setHTML(host, uploading + items.map(item => {
        const id = String(item.id ?? '');
        const safeId = Dom.escapeHtml(id);
        const filename = item.filename || item.name || '';
        const bytes = Number(item.bytes ?? item.byte_size ?? 0);
        const content = item.dataUrl || item.previewUrl || '';
        const remove = `<button type="button" class="ba-attachment__remove" data-remove-attachment="${safeId}" aria-label="${Dom.escapeHtml(t('移除'))}">&times;</button>`;
        if (item.kind === 'image') {
          if (!content) {
            return `<span class="ba-attachment" data-attachment-id="${safeId}" title="${Dom.escapeHtml(filename)}">`
              + `<span class="ba-attachment__meta"><strong>${Dom.escapeHtml(filename)}</strong><small>${Dom.escapeHtml(kindLabel.image)} · ${Dom.escapeHtml(this.formatBytes(bytes))}</small></span>${remove}</span>`;
          }
          return `<span class="ba-attachment ba-attachment--media" data-attachment-id="${safeId}" title="${Dom.escapeHtml(filename)}">`
            + `<img class="ba-attachment__thumb" alt="${Dom.escapeHtml(filename)}" src="${Dom.escapeHtml(content)}">${remove}</span>`;
        }
        if (item.kind === 'video') {
          if (!content) {
            const label = kindLabel[item.kind] || t('资料');
            return `<span class="ba-attachment" data-attachment-id="${safeId}">`
              + `<span class="ba-attachment__meta"><strong>${Dom.escapeHtml(filename)}</strong>`
              + `<small>${Dom.escapeHtml(label)} · ${Dom.escapeHtml(this.formatBytes(bytes))}</small></span>`
              + `${remove}</span>`;
          }
          return `<span class="ba-attachment ba-attachment--media" data-attachment-id="${safeId}" title="${Dom.escapeHtml(filename)}">`
            + `<video class="ba-attachment__thumb" muted preload="metadata" src="${Dom.escapeHtml(content)}"></video>${remove}</span>`;
        }
        const label = kindLabel[item.kind] || (item.truncated ? t('已截断') : t('资料'));
        return `<span class="ba-attachment" data-attachment-id="${safeId}">`
          + `<span class="ba-attachment__meta"><strong>${Dom.escapeHtml(filename)}</strong>`
          + `<small>${Dom.escapeHtml(label)} · ${Dom.escapeHtml(this.formatBytes(bytes))}</small></span>`
          + `${remove}</span>`;
      }).join(''));
      this.syncComposerState();
    },

    collectAttachmentIds() {
      return (this.draftAttachments || []).map(item => String(item.id ?? '')).filter(Boolean);
    },

    readFileAsDataUrl(file) {
      return new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ''));
        reader.onerror = () => reject(new Error(t('读取文件失败')));
        reader.readAsDataURL(file);
      });
    },

    isTextLikeFile(file) {
      if (!file) return false;
      if (/^text\//.test(file.type) || /(json|xml|yaml|csv|javascript|typescript)/.test(file.type || '')) return true;
      return /\.(txt|md|markdown|json|ya?ml|csv|tsv|log|xml|html?|css|js|jsx|ts|tsx|py|sh|sql|ini|conf|env)$/i.test(file.name || '');
    },

    async readLocalDraftAttachment(file) {
      const id = `draft_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
      const isImage = /^image\//.test(file.type);
      const isVideo = /^video\//.test(file.type);
      if (isImage || isVideo) {
        const dataUrl = await this.readFileAsDataUrl(file);
        return { id, localOnly: true, kind: isImage ? 'image' : 'video', filename: file.name, mime: file.type || (isImage ? 'image/png' : 'video/mp4'), bytes: file.size, dataUrl, file };
      }
      if (this.isTextLikeFile(file)) {
        const raw = await file.text();
        const maxChars = 64 * 1024;
        const truncated = raw.length > maxChars;
        return {
          id,
          localOnly: true,
          kind: 'file',
          filename: file.name,
          mime: file.type || 'text/plain',
          bytes: file.size,
          textContent: truncated ? raw.slice(0, maxChars) : raw,
          truncated,
          file,
        };
      }
      return {
        id,
        localOnly: true,
        kind: 'file',
        filename: file.name,
        mime: file.type || 'application/octet-stream',
        bytes: file.size,
        truncated: false,
        file,
      };
    },

    async uploadFiles(fileList) {
      if (this.mode !== 'manage' && this.mode !== 'chat') return;
      const files = Array.from(fileList || []);
      if (!files.length) return;
      if ((this.draftAttachments?.length || 0) + files.length > 5) {
        this.appendError(t('一条消息最多附加 5 个附件'));
        return;
      }
      const total = files.reduce((sum, file) => sum + file.size, 0)
        + (this.draftAttachments || []).reduce((sum, item) => sum + Number(item.bytes || 0), 0);
      if (total > 48 * 1024 * 1024) {
        this.appendError(t('附件总大小不能超过 48 MiB'));
        return;
      }
      for (const file of files) {
        if (/^image\//.test(file.type) && file.size > 4 * 1024 * 1024) {
          this.appendError(t('单张图片不能超过 4 MiB'));
          return;
        }
        if (/^(video|audio)\//.test(file.type) && file.size > 16 * 1024 * 1024) {
          this.appendError(t('单个视频或音频不能超过 16 MiB'));
          return;
        }
        if (!/^(image|video|audio)\//.test(file.type) && file.size > 8 * 1024 * 1024) {
          this.appendError(t('单个文档不能超过 8 MiB'));
          return;
        }
      }
      if (this.mode === 'chat') {
        this.uploads += files.length;
        this.renderAttachments();
        try {
          const added = await Promise.all(files.map(file => this.readLocalDraftAttachment(file)));
          this.draftAttachments = [...(this.draftAttachments || []), ...added];
        } catch (error) {
          this.appendError(error.message || t('读取附件失败'));
        } finally {
          this.uploads = Math.max(0, this.uploads - files.length);
          this.renderAttachments();
        }
        return;
      }
      this.uploads += files.length;
      this.renderAttachments();
      try {
        const form = new FormData();
        files.forEach(file => form.append('files', file, file.name));
        if (this.activeId) form.append('thread_id', this.activeId);
        const response = await fetch('/api/agent/manage/attachments', {
          method: 'POST',
          credentials: 'same-origin',
          headers: await this.csrfHeaders(),
          body: form
        });
        if (response.status === 404) return this.showUnavailable();
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('附件上传失败'));
        const added = Array.isArray(data.attachments) ? data.attachments : [];
        this.draftAttachments = [...(this.draftAttachments || []), ...added];
        if (Array.isArray(data.errors) && data.errors.length) {
          this.appendError(data.errors.map(item => `${item.filename}: ${item.error}`).join('；'));
        }
      } catch (error) {
        this.appendError(error.message || t('附件上传失败'));
      } finally {
        this.uploads = Math.max(0, this.uploads - files.length);
        this.renderAttachments();
      }
    },

    async openLinkDialog() {
      if (this.mode !== 'manage') return;
      if (typeof Dialog === 'undefined') return;
      const modal = Dialog.showModal({
        title: t('添加链接'),
        width: 560,
        content: `<div class="form-group"><label for="baLinkUrl">${Dom.escapeHtml(t('资料链接'))}</label>`
          + `<input type="url" id="baLinkUrl" class="blora-input" placeholder="https://" autocomplete="off"></div>`
          + `<p id="baLinkStatus" role="status" aria-live="polite"></p>`,
        footer: `<button type="button" class="blora-button" data-variant="outline" data-link-cancel>${Dom.escapeHtml(t('取消'))}</button>`
          + `<button type="button" class="blora-button" data-variant="primary" data-link-save>${Dom.escapeHtml(t('抓取链接'))}</button>`
      });
      const element = modal.element;
      const input = element.querySelector('#baLinkUrl');
      const status = element.querySelector('#baLinkStatus');
      const save = element.querySelector('[data-link-save]');
      const close = () => element.close('cancel');
      element.querySelector('[data-link-cancel]')?.addEventListener('click', close);
      const submit = async () => {
        const url = (input?.value || '').trim();
        if (!/^https?:\/\//i.test(url)) {
          if (status) status.textContent = t('请输入 http(s) 链接');
          return;
        }
        save.disabled = true;
        if (status) status.textContent = t('正在抓取链接...');
        try {
          const response = await fetch('/api/agent/manage/attachments/url', {
            method: 'POST',
            credentials: 'same-origin',
            headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
            body: JSON.stringify({ url, thread_id: this.activeId || undefined })
          });
          const data = await response.json().catch(() => ({}));
          if (!response.ok) throw new Error(data.error || t('抓取链接失败'));
          if (data.attachment) {
            this.draftAttachments = [...(this.draftAttachments || []), data.attachment];
            this.renderAttachments();
          }
          element.close('saved');
        } catch (error) {
          if (status) status.textContent = error.message || t('抓取链接失败');
          save.disabled = false;
        }
      };
      save?.addEventListener('click', submit);
      input?.addEventListener('keydown', (event) => {
        if (event.key === 'Enter') { event.preventDefault(); submit(); }
      });
      setTimeout(() => input?.focus(), 0);
    },

    async removeAttachment(id) {
      const key = String(id ?? '');
      const target = (this.draftAttachments || []).find(item => String(item.id ?? '') === key);
      this.draftAttachments = (this.draftAttachments || []).filter(item => String(item.id ?? '') !== key);
      this.renderAttachments();
      if (!target || target.localOnly || this.runLocation === 'local') return;
    },

    referenceAttachment(id) {
      const key = String(id ?? '');
      const sources = [
        ...(this.threadAttachments || []),
        ...(this.messages || []).flatMap(message => (Array.isArray(message.attachments) ? message.attachments : []))
      ];
      const found = sources.find(item => String(item.id ?? '') === key);
      if (!found) return;
      if ((this.draftAttachments || []).some(item => String(item.id ?? '') === key)) return;
      if ((this.draftAttachments || []).length >= 5) {
        this.appendError(t('一条消息最多附加 5 个附件'));
        return;
      }
      this.draftAttachments = [...(this.draftAttachments || []), found];
      this.renderAttachments();
    },

    messageAttachmentsHtml(attachments) {
      if (!Array.isArray(attachments) || !attachments.length) return '';
      return `<div class="ba-message-attachments">${attachments.map(item => {
        const id = String(item.id ?? '');
        const safeId = Dom.escapeHtml(id);
        const label = item.filename || item.name || `#${id}`;
        const canReference = this.mode === 'chat' && !!id;
        return `<span class="ba-message-attachment">${Dom.escapeHtml(label)}`
          + (canReference ? ` <button type="button" class="ba-message-attachment__ref" data-reference-attachment="${safeId}">${Dom.escapeHtml(t('重新引用'))}</button>` : '')
          + '</span>';
      }).join('')}</div>`;
    },

    async loadModels() {
      try {
        const response = await fetch('/api/user/models', { credentials: 'same-origin' });
        if (response.status === 404) {
          this.showUnavailable();
          return;
        }
        const data = response.ok ? await response.json() : [];
        this.models = Array.isArray(data) ? data : [];
      } catch (_) {
        this.models = [];
      }
      const selected = this.selectedModel();
      if (selected) this.setModel(selected);
      this.renderModelSelect();
    },

    _getModelsIndex() {
      const models = Array.isArray(this.models) ? this.models : [];
      const cached = this._modelsIndexCache;
      if (cached && cached.source === models && cached.length === models.length) return cached;
      const byId = new Map();
      const chat = [];
      const image = [];
      for (const model of models) {
        if (!model) continue;
        const id = model.id;
        if (id != null && id !== '') {
          const key = String(id);
          if (!byId.has(key)) byId.set(key, model);
        }
        if (model.output_kind === 'image') image.push(model);
        else chat.push(model);
      }
      this._modelsIndexCache = { source: models, length: models.length, byId, chat, image };
      return this._modelsIndexCache;
    },

    _getModelById(id) {
      if (id == null || id === '') return null;
      return this._getModelsIndex().byId.get(String(id)) || null;
    },

    modelsForMode() {
      const cache = this._getModelsIndex();
      return this.mode === 'imagine' ? cache.image : cache.chat;
    },

    renderModelSelect() {
      const models = this.modelsForMode();
      const previous = this.selectedModel();
      const previousModel = this._getModelById(previous);
      const previousAvailable = previousModel && (this.mode === 'imagine'
        ? previousModel.output_kind === 'image'
        : previousModel.output_kind !== 'image');
      if (previousAvailable) {
        this.setModel(previous);
        return;
      }
      const preferred = this._defaultSessionModelId?.() || '';
      if (preferred && models.some(model => model && String(model.id) === preferred)) {
        this.setModel(preferred);
        return;
      }
      this.setModel(models[0]?.id || '');
    },

    _defaultSessionModelId() {
      const p = this._newSessionDefaults || {};
      const provider = String(p.new_session_provider || '').trim();
      const modelName = String(p.new_session_model || '').trim();
      if (!modelName) return '';
      const combined = provider ? `${provider}::${modelName}` : modelName;
      const models = Array.isArray(this.models) ? this.models : [];
      const target = models.find(m => m && (
        m.id === combined
        || (provider && m.provider_id === provider && m.model_id === modelName)
        || (!provider && m.model_id === modelName)
      ));
      return target ? target.id : '';
    },

    _resolveSessionModelId() {
      const selected = this.selectedModel();
      if (selected) return selected;
      const preferred = this._defaultSessionModelId();
      if (preferred) return preferred;
      const first = this.modelsForMode()[0];
      return first ? first.id : '';
    },

    modelDisplayName(id) {
      const raw = String(id || '').trim();
      if (!raw) return '';
      const model = this._getModelById(raw);
      if (model) return this.modelPickerLabel(model, raw);
      const sep = raw.indexOf('::');
      const provider = sep > 0 ? raw.slice(0, sep) : '';
      const modelId = sep > 0 ? raw.slice(sep + 2) : raw;
      const opaque = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(modelId)
        || /^model_\d{10,}/i.test(modelId);
      const label = opaque ? `${modelId.slice(0, 8)}…` : modelId;
      return provider ? `${provider} · ${label}` : label;
    },

    modelPickerLabel(model, id) {
      if (!model) return this.modelDisplayName(id) || t('暂无可用模型');
      const opaque = value => /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(String(value || ''))
        || /^model_\d{10,}/i.test(String(value || ''));
      const rawName = [model.name, model.alias, model.upstream_model_id]
        .find(value => value && String(value).trim() && !opaque(value));
      const rawId = model.model_id || String(model.id ?? id ?? '');
      const name = rawName || (opaque(rawId) ? `${String(rawId).slice(0, 8)}…` : rawId);
      const provider = model.provider_name || model.provider || '';
      return provider && provider !== name ? `${provider} · ${name}` : name;
    },

    setModel(id) {
      const input = document.getElementById('baModel');
      const button = document.getElementById('baModelPicker');
      if (input) input.value = id || '';
      const model = this._getModelById(id);
      if (button) {
        const label = this.modelPickerLabel(model, id);
        let labelEl = button.querySelector('.ba-model-picker-label');
        let iconEl = button.querySelector('.ba-model-series-icon');
        if (!labelEl) {
          labelEl = document.createElement('span');
          labelEl.className = 'ba-model-picker-label';
          button.appendChild(labelEl);
        }
        if (labelEl.textContent !== label) labelEl.textContent = label;
        button.title = label;
        const iconUrl = safeSeriesIconUrl(model?.series_icon_url);
        if (button._crModelIconUrl !== iconUrl) {
          if (!iconUrl) {
            iconEl?.remove();
          } else if (iconEl) {
            iconEl.src = iconUrl;
          } else if (labelEl) {
            iconEl = document.createElement('img');
            iconEl.className = 'ba-model-series-icon';
            iconEl.alt = '';
            iconEl.addEventListener('error', () => iconEl.remove(), { once: true });
            iconEl.src = iconUrl;
            button.insertBefore(iconEl, labelEl);
          }
          button._crModelIconUrl = iconUrl;
        }
        button.disabled = !this.modelsForMode().length;
      }
      this.applyThinkingControls();
    },

    async openModelLibrary() {
      if (this.modelLibraryDialog || this._modelLibraryOpening) return;
      this._modelLibraryOpening = true;
      try {
        await customElements.whenDefined('blora-dialog');
      } finally {
        this._modelLibraryOpening = false;
      }
      if (this.modelLibraryDialog) return;
      const escape = Dom.escapeHtml;
      const modal = Dialog.showModal({
        title: t('模型库'),
        content: `<div class="ba-model-library">`
          + `<div id="baModelLibraryFilterHost"></div>`
          + `<div class="ba-model-library-split">`
          + `<nav class="ba-model-provider-pane" aria-label="${escape(t('供应商'))}">`
          + `<div class="ba-model-provider-list" data-provider-list role="listbox" aria-label="${escape(t('供应商'))}"></div>`
          + `</nav>`
          + `<section class="ba-model-library-main" aria-live="polite">`
          + `<div class="ba-model-library-head"><strong data-provider-title></strong><span class="ba-model-library-count" data-model-count></span></div>`
          + `<div class="ba-model-library-list" data-model-list></div>`
          + `</section>`
          + `</div></div>`,
        width: 1040
      });
      this.modelLibraryDialog = modal.element;
      modal.element.classList.add('ba-model-library-dialog');
      const list = modal.element.querySelector('[data-model-list]');
      const providerList = modal.element.querySelector('[data-provider-list]');
      const providerTitle = modal.element.querySelector('[data-provider-title]');
      const modelCount = modal.element.querySelector('[data-model-count]');
      const filterHost = modal.element.querySelector('#baModelLibraryFilterHost');

      const allModels = this.modelsForMode();
      const providerInfo = (model) => {
        const providerKey = String(model.provider_id ?? model.provider ?? model.provider_name ?? '');
        const providerName = model.provider_name || model.provider || providerKey || t('未分组');
        const team = model.team_name || '';
        return { key: `${team}\u241f${providerKey}`, providerKey, name: providerName, team };
      };
      const cachedSearch = this._modelLibrarySearchCache;
      let modelSearchIndex = cachedSearch && cachedSearch.source === allModels && cachedSearch.length === allModels.length
        ? cachedSearch.index
        : null;
      if (!modelSearchIndex) {
        modelSearchIndex = new Map(allModels.map(model => {
          const info = providerInfo(model);
          return [model, `${model.name || ''} ${model.id ?? ''} ${model.model_id || ''} ${model.alias || ''} ${info.name} ${info.providerKey} ${info.team}`.toLowerCase()];
        }));
        this._modelLibrarySearchCache = { source: allModels, length: allModels.length, index: modelSearchIndex };
      }
      const teamSet = new Set();
      const totalByProvider = new Map();
      for (const model of allModels) {
        const info = providerInfo(model);
        if (model.team_name) teamSet.add(model.team_name);
        totalByProvider.set(info.key, (totalByProvider.get(info.key) || 0) + 1);
      }
      const teams = [...teamSet].sort();
      const passLabel = t('通过');
      const iconCache = new Map();
      const cardIconHtml = (model) => {
        const raw = String(model?.series_icon_url || '');
        if (!iconCache.has(raw)) iconCache.set(raw, modelSeriesIconHtml(model, escape));
        return iconCache.get(raw);
      };

      const priceValue = (model, key) => {
        const value = model[`${key}_price_per_1k_tokens`] ?? model[`${key}_price`];
        return value == null || value === '' ? null : Number(value);
      };
      const modelIsFree = (model) => {
        const input = priceValue(model, 'input');
        const output = priceValue(model, 'output');
        if (input == null && output == null) return false;
        return !((input || 0) > 0 || (output || 0) > 0);
      };
      const modelSupportsThinking = (model) => this.thinking?.[model.id]?.supports_thinking === true
        || model.supports_thinking === true;
      const cardHtml = (model, selectedId) => {
        const selected = String(model.id) === selectedId;
        const info = providerInfo(model);
        const opaqueValue = value => /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(String(value || ''))
          || /^model_\d{10,}/i.test(String(value || ''));
        const rawName = [model.name, model.alias, model.upstream_model_id]
          .find(value => value && String(value).trim() && !opaqueValue(value)) || '';
        const opaqueId = model.model_id || String(model.id ?? '');
        const name = rawName || (opaqueValue(opaqueId)
          ? `${String(opaqueId).slice(0, 8)}…`
          : String(model.id ?? opaqueId));
        const rawId = model.model_id ?? (String(model.id ?? '').includes('::') ? String(model.id).split('::').slice(1).join('::') : String(model.id ?? ''));
        const metaParts = [];
        if (rawId && rawId !== name) metaParts.push(rawId);
        if (model.alias && model.alias !== name && model.alias !== rawId) metaParts.push(model.alias);
        if (model.series) metaParts.push(model.series);
        if (teams.length > 1 && info.team) metaParts.push(info.team);
        const input = priceValue(model, 'input');
        const output = priceValue(model, 'output');
        const price = input != null || output != null
          ? `${t('入')} ${input != null ? `¥${input}` : '—'} · ${t('出')} ${output != null ? `¥${output}` : '—'} /1K`
          : '';
        const badges = [];
        if (selected) badges.push(`<span class="ba-model-badge ba-model-badge--current">${t('当前')}</span>`);
        if (modelIsFree(model)) badges.push(`<span class="ba-model-badge">${t('免费')}</span>`);
        if (this.mode !== 'imagine' && modelSupportsThinking(model)) badges.push(`<span class="ba-model-badge">${t('思考')}</span>`);
        if (model.test_ok === true) {
          const testParts = [passLabel];
          if (model.test_latency_ms != null) testParts.push(`${model.test_latency_ms}ms`);
          if (model.test_tokens_per_second != null) testParts.push(`${model.test_tokens_per_second}t/s`);
          badges.push(`<span class="blora-tag" data-variant="success">${escape(testParts.join(' · '))}</span>`);
        } else if (model.test_ok === false) {
          badges.push(`<span class="blora-tag" data-variant="warning">${t('未通过')}</span>`);
        }
        if (model.provider_enabled === false) badges.push(`<span class="ba-model-badge">${t('已禁用')}</span>`);
        if (model.is_hidden === true) badges.push(`<span class="ba-model-badge">${t('已隐藏')}</span>`);
        const description = model.description ? `<span class="ba-model-row__desc">${escape(model.description)}</span>` : '';
        return `<button type="button" class="blora-card ba-model-card ba-model-row" data-model-id="${escape(String(model.id))}" aria-pressed="${selected}">`
          + `<span class="ba-model-row__main">`
          + `<strong class="ba-model-title">${cardIconHtml(model)}<span class="ba-model-title-text">${escape(name)}</span></strong>`
          + `${metaParts.length ? `<span class="ba-model-row__meta">${escape(metaParts.join(' · '))}</span>` : ''}`
          + `${description}`
          + `</span>`
          + `<span class="ba-model-row__aside">`
          + `${price ? `<span class="ba-model-price">${escape(price)}</span>` : ''}`
          + `${badges.length ? `<span class="ba-model-row__badges">${badges.join('')}</span>` : ''}`
          + `</span>`
          + `</button>`;
      };
      const providerHtml = (group, selectedKey) => {
        const total = totalByProvider.get(group.key) || group.models.length;
        const countText = group.models.length === total ? `${total}` : `${group.models.length}/${total}`;
        const initial = Array.from(group.name.trim())[0] || '?';
        const teamLabel = teams.length > 1 && group.team ? `<small>${escape(group.team)}</small>` : '';
        return `<button type="button" class="ba-model-provider${group.key === selectedKey ? ' is-active' : ''}" role="option" aria-selected="${group.key === selectedKey}" data-provider-key="${escape(group.key)}">`
          + `<span class="ba-model-provider__avatar" aria-hidden="true">${escape(initial.toUpperCase())}</span>`
          + `<span class="ba-model-provider__body"><strong>${escape(group.name)}</strong>${teamLabel}</span>`
          + `<span class="ba-model-provider__count">${escape(countText)}</span>`
          + `</button>`;
      };
      const compactViewport = typeof window.matchMedia === 'function'
        && window.matchMedia('(max-width: 430px)').matches;
      const chunkSize = watchLayout ? 24 : (compactViewport ? 40 : 140);
      let renderToken = 0;
      let selectedProviderKey = null;
      let lastState = null;
      let loadMoreObserver = null;
      let loadMoreEl = null;
      let loadMoreScrollHandler = null;

      const disconnectLoadMore = () => {
        loadMoreObserver?.disconnect?.();
        loadMoreObserver = null;
        if (loadMoreScrollHandler) {
          list.removeEventListener('scroll', loadMoreScrollHandler);
          loadMoreScrollHandler = null;
        }
        loadMoreEl?.remove?.();
        loadMoreEl = null;
      };

      const appendModels = (slice, selectedId) => {
        const html = slice.map(model => cardHtml(model, selectedId)).join('');
        if (html) list.insertAdjacentHTML('beforeend', html);
      };

      const createLoadMore = (getMore, selectedId, token, hasMore) => {
        disconnectLoadMore();
        const more = document.createElement('div');
        more.className = 'ba-model-load-more';
        more.dataset.loadMore = '';
        more.setAttribute('aria-hidden', 'true');
        list.appendChild(more);
        loadMoreEl = more;
        let loading = false;
        const loadNextPage = () => {
          if (loading || token !== renderToken || !modal.element.isConnected) return;
          loading = true;
          const slice = getMore();
          if (!slice.length) {
            disconnectLoadMore();
            return;
          }
          more.remove();
          appendModels(slice, selectedId);
          if (hasMore()) {
            list.appendChild(more);
            if (loadMoreObserver) {
              loadMoreObserver.unobserve(more);
              loadMoreObserver.observe(more);
            }
          } else {
            disconnectLoadMore();
          }
          loading = false;
        };
        if (typeof IntersectionObserver === 'function') {
          loadMoreObserver = new IntersectionObserver((entries) => {
            if (entries.some(entry => entry.isIntersecting)) loadNextPage();
          }, { root: list, rootMargin: '240px 0px 240px 0px' });
          loadMoreObserver.observe(more);
        } else {
          const onScroll = () => {
            if (!modal.element.isConnected || !loadMoreEl) return;
            if (list.scrollTop + list.clientHeight >= list.scrollHeight - 240) loadNextPage();
          };
          loadMoreScrollHandler = onScroll;
          list.addEventListener('scroll', onScroll, { passive: true });
        }
        return more;
      };

      const renderProviders = (groups, selectedKey) => {
        const scrollTop = providerList.scrollTop;
        setHTML(providerList, groups.map(group => providerHtml(group, selectedKey)).join(''));
        providerList.scrollTop = scrollTop;
      };

      const render = (state) => {
        const st = state || filterBar?.getState?.() || {};
        lastState = st;
        const keyword = (st.q || '').trim().toLowerCase();
        const team = st.team || '';
        const freeOnly = st.free === '1';
        const thinkingOnly = st.thinking === '1';
        const sort = st.sort || 'default';

        let models = allModels.filter(model => {
          if (keyword && !(modelSearchIndex.get(model) || '').includes(keyword)) return false;
          if (team && model.team_name !== team) return false;
          if (freeOnly && !modelIsFree(model)) return false;
          if (thinkingOnly && !modelSupportsThinking(model)) return false;
          return true;
        });

        const priceOf = (model, key) => priceValue(model, key) || 0;
        if (sort === 'name_asc') models = [...models].sort((a, b) => String(a.name || a.id).localeCompare(String(b.name || b.id)));
        else if (sort === 'price_asc') models = [...models].sort((a, b) => priceOf(a, 'input') - priceOf(b, 'input'));
        else if (sort === 'price_desc') models = [...models].sort((a, b) => priceOf(b, 'input') - priceOf(a, 'input'));

        const grouped = new Map();
        for (const model of models) {
          const info = providerInfo(model);
          let group = grouped.get(info.key);
          if (!group) {
            group = { key: info.key, name: info.name, team: info.team, models: [] };
            grouped.set(info.key, group);
          }
          group.models.push(model);
        }
        const groups = [...grouped.values()].sort((a, b) => String(a.team).localeCompare(String(b.team)) || a.name.localeCompare(b.name));
        if (!groups.some(group => group.key === selectedProviderKey)) {
          const currentModel = this._getModelById(this.selectedModel());
          const currentKey = currentModel ? providerInfo(currentModel).key : null;
          selectedProviderKey = currentKey && groups.some(group => group.key === currentKey)
            ? currentKey
            : (groups[0]?.key || null);
        }

        disconnectLoadMore();
        filterBar?.setResultCount(`${models.length} / ${allModels.length} ${t('个模型')}`);
        renderProviders(groups, selectedProviderKey);
        const group = groups.find(item => item.key === selectedProviderKey) || null;
        providerTitle.textContent = group ? group.name : t('模型库');
        modelCount.textContent = group ? `${group.models.length} ${t('个模型')}` : '';
        list.scrollTop = 0;
        const token = ++renderToken;
        if (!group) {
          setHTML(list, `<p role="status" class="ba-model-empty">${t('暂无可用模型')}</p>`);
          return;
        }
        const selectedId = this.selectedModel();
        const slice = group.models.slice(0, chunkSize);
        setHTML(list, slice.map(model => cardHtml(model, selectedId)).join(''));
        if (slice.length < group.models.length) {
          let index = slice.length;
          createLoadMore(() => {
            const nextEnd = Math.min(index + chunkSize, group.models.length);
            const result = group.models.slice(index, nextEnd);
            index = nextEnd;
            return result;
          }, selectedId, token, () => index < group.models.length);
        }
      };

      providerList.addEventListener('click', (event) => {
        const button = event.target?.closest?.('.ba-model-provider[data-provider-key]');
        if (!button || !providerList.contains(button)) return;
        if (button.dataset.providerKey === selectedProviderKey) return;
        selectedProviderKey = button.dataset.providerKey;
        render(lastState);
      });

      list.addEventListener('click', (event) => {
        const card = event.target?.closest?.('.ba-model-card[data-model-id]');
        if (!card || !list.contains(card)) return;
        this.setModel(card.dataset.modelId);
        modal.element.close('api');
      });

      let filterBar = null;

      if (filterHost && typeof window.PageFilterBar === 'function') {
        filterBar = new window.PageFilterBar({
          container: filterHost,
          t: (k) => t(k),
          sticky: false,
          compact: true,
          searchLabel: '搜索模型',
          searchPlaceholder: '搜索模型、供应商、Team...',
          searchDebounceMs: 0,
          defaults: { q: '', team: '', free: '', thinking: '', sort: 'default' },
          labels: { team: 'Team', free: '价格', thinking: '能力' },
          quickChips: [
            { id: 'ba-free', key: 'free', value: '1', label: '免费模型', groupLabel: '价格' },
            { id: 'ba-think', key: 'thinking', value: '1', label: '支持思考', groupLabel: '能力', visible: () => this.mode !== 'imagine' }
          ],
          sortOptions: [
            { value: 'default', label: '默认排序' },
            { value: 'name_asc', label: '名称 A-Z' },
            { value: 'price_asc', label: '价格低→高' },
            { value: 'price_desc', label: '价格高→低' }
          ],
          advancedFields: [
            { key: 'team', label: 'Team', allLabel: '全部 Team', visible: () => teams.length > 1 }
          ],
          onChange: (st) => render(st)
        });
        filterBar.mount();
        if (teams.length > 1) filterBar.setOptions('team', teams.map(tm => ({ value: tm, label: tm })));
      }

      modal.promise.finally(() => {
        renderToken += 1;
        disconnectLoadMore();
        filterBar?.destroy?.();
        this.modelLibraryDialog = null;
        document.body.classList.remove('ba-model-library-active');
        document.getElementById('baModelPicker')?.focus();
      });
      document.body.classList.add('ba-model-library-active');
      render();
      if (!compactViewport) filterHost?.querySelector('[data-ml-filter="q"]')?.focus();
    },

    async loadThinking() {
      try {
        const response = await fetch('/api/playground/thinking-capabilities', { credentials: 'same-origin' });
        this.thinking = response.ok ? await response.json() : {};
      } catch (_) {
        this.thinking = {};
      }
      this.applyThinkingControls();
    },

    applyThinkingControls() {
      const modelId = document.getElementById('baModel')?.value || '';
      const caps = this.thinking[modelId] || {};
      const thinking = document.getElementById('baThinkingWrap');
      const reasoning = document.getElementById('baReasoningWrap');
      if (thinking) thinking.hidden = this.mode !== 'chat' || !caps.supportsThinking;
      if (reasoning) reasoning.hidden = this.mode !== 'chat' || !caps.supportsThinkingBudget;
    },

    async loadBalance() {
      try {
        const response = await fetch('/api/user/balance', { credentials: 'same-origin' });
        const data = response.ok ? await response.json() : {};
        const label = document.getElementById('baBalance');
        if (label) label.textContent = `${Number(data.balance || 0).toFixed(0)} ${t('积分')}`;
      } catch (_) { /* 余额显示保持上次的值 */ }
    },

    connectorById(id) {
      return (this.connectors || []).find(item => item.id === id) || null;
    },

    async loadConnectors(background = false) {
      if (!background && this._connectorsPromise) return this._connectorsPromise;
      const request = this._loadConnectors(background);
      if (!background) {
        this._connectorsPromise = request;
        try {
          return await request;
        } finally {
          if (this._connectorsPromise === request) this._connectorsPromise = null;
        }
      }
      return request;
    },

    async _loadConnectors(background = false) {
      const previous = this.connectors;
      try {
        const response = await fetch('/api/connectors', { credentials: 'same-origin' });
        if (background && !response.ok) return;
        const connectors = response.ok ? await response.json() : [];
        if (background && (previous !== this.connectors || !Array.isArray(connectors))) return;
        if (background && JSON.stringify(previous) === JSON.stringify(connectors)) return true;
        this.connectors = connectors;
      } catch (_) {
        if (background) return;
        this.connectors = [];
      }
      if (!Array.isArray(this.connectors)) this.connectors = [];
      const active = this.connectors.filter(item => item.status === 'active');
      if (this.connectorId && !active.some(item => item.id === this.connectorId)) {
        this.connectorId = active.find(item => item.id === 'local')?.id || active[0]?.id || 'local';
      }
      this.runLocation = 'local';
      if (!this.connectorId) this.connectorId = active.find(item => item.id === 'local')?.id || active.find(item => item.online)?.id || active[0]?.id || 'local';
      this.renderRunLocation();
      this.renderConnectorStatus();
      return true;
    },

    renderRunLocation() {
      const select = document.getElementById('baRunLocation');
      if (!select) return;
      const active = this.connectors.filter(item => item.status === 'active');
      select.replaceChildren();
      active.forEach(connector => {
        const option = document.createElement('blora-option');
        option.setAttribute('value', `local:${connector.id}`);
        option.textContent = `${connector.name || t('本机电脑')}${connector.online ? '' : t('（离线）')}`;
        select.appendChild(option);
      });
      const value = this.connectorId ? `local:${this.connectorId}` : 'local:local';
      select.setAttribute('value', value);
      select.value = value;
      this.renderContextSummary();
    },

    restoreRunLocation() {
      this.runLocation = 'local';
      const connector = this.connectorById(null) || this.connectorById('local') || (this.connectors || []).find(item => item.status === 'active');
      this.connectorId = connector?.id || 'local';
      this.renderRunLocation();
      this.renderConnectorStatus();
    },

    persistRunLocation() {
      this.runLocation = 'local';
      if (this.connectorId) {
        try { localStorage.setItem('baConnectorId', this.connectorId); } catch (_) {}
      }
    },

    async selectRunLocation(value) {
      const raw = String(value || '');
      const nextConnectorId = raw.startsWith('local:') ? raw.slice(6) : 'local';
      if (!this.connectorById(nextConnectorId) && nextConnectorId !== 'local') return this.renderRunLocation();
      this.localContextVersion++;
      this.localSession = null;
      this.runLocation = 'local';
      this.connectorId = nextConnectorId;
      this.persistRunLocation();
      this.applyModeChrome();
      this.stopLocalEvents();
      this.setStreaming(false);
      this.activeId = null;
      this.messages = [];
      this.pendingApproval = null;
      this.localThreadId = null;
      this.localRequestId = null;
      this.localAssistant = '';
      this.localReasoning = '';
      this.localApprovals = [];
      this.localInputs = [];
      this.localRecap = null;
      this.localPlan = null;
      this.recapOverride = null;
      this.pendingUserEchoes = [];
      this.clearLocalRecovery();
      this.syncLocalPermission('auto');
      this.localStopped = false;
      this.localSequence = 0;
      const title = document.getElementById('baHistoryTitle');
      if (title) title.textContent = t('本机会话');
      this.renderRunLocation();
      this.renderConnectorStatus();
      await this.loadWorkspaces();
      this.renderAgentMode();
      await this.loadHistory();
      this.renderThread();
    },

    async refreshConnectorLocation() {
      await this.loadConnectors();
      this.renderRunLocation();
      this.renderConnectorStatus();
      await this.loadWorkspaces();
      this.renderAgentMode();
    },

    syncRightPanel(options = {}) {
      const connector = this.connectorById(this.connectorId);
      const local = this.mode === 'chat' && this.runLocation === 'local';
      window.BaRightPanel?.sync(this, connector, this.localSession, local, options.switching === true);
    },

    saveRecapChoice() {
      if (!this.localThreadId || this.recapOverride == null) return;
      try { localStorage.setItem(`baRecap:${this.connectorId}:${this.localThreadId}`, String(this.recapOverride)); } catch (_) {}
    },

    renderRecapChoice() {
      const label = document.getElementById('baRecapSetting');
      if (!label) return;
      label.hidden = !this.connectorById(this.connectorId)?.supportsRecap;
      document.getElementById('baRecap').checked = this.recapOverride !== false;
    },

    renderConnectorStatus() {
      this.renderRecapChoice();
      this.syncRightPanel();
      const host = document.getElementById('baConnectorStatus');
      if (!host) return;
      const connector = this.connectorById(this.connectorId);
      const showStatus = this.mode === 'chat' && this.runLocation === 'local' && !!this.connectorId
        && (!connector?.online || connector?.supportsModelPin === false || !!this.localInterrupted);
      if (!showStatus) {
        if (host._crFadeTimer) { clearTimeout(host._crFadeTimer); host._crFadeTimer = null; }
        host.classList.remove('cr-fade-out', 'cr-fade-in');
        host.hidden = true;
        host.replaceChildren();
        return;
      }
      const wasHidden = host.hidden;
      host.hidden = false;
      host.dataset.tone = connector?.online ? 'normal' : 'danger';
      let text = '';
      if (!connector) text = t('连接器已被移除或撤销。');
      else if (this.localInterrupted && !this.localReviewReady) text = t('上次运行结果未知；完成人工核查后才能再次发送。');
      else if (this.localInterrupted) text = t('人工核查已记录，下一次发送会使用新的请求。');
      else if (!connector.online) text = `${connector.name} ${t('当前离线。进行中的运行会标记为中断，请人工核查后再继续。')}`;
      else if (connector.supportsModelPin === false) text = `${connector.name} ${t('已连接，但连接器版本过旧，模型切换不会生效；请重启或升级本机 Blora。')}`;
      if (wasHidden) {
        if (host._crFadeTimer) { clearTimeout(host._crFadeTimer); host._crFadeTimer = null; }
        host.textContent = text;
        this.fadeInElement(host);
      } else {
        this.setFadeText(host, text);
      }
    },

    toggleDaemonPanel() {
      const panel = document.getElementById('baDaemonPanel');
      if (!panel) return;
      if (!panel.hidden) { this.hideDaemonPanel(); return; }
      this.refreshDaemonStatus().catch(() => {});
    },

    hideDaemonPanel() {
      const panel = document.getElementById('baDaemonPanel');
      document.getElementById('baDaemonToggle')?.setAttribute('aria-expanded', 'false');
      if (!panel) return;
      if (this.daemonCloseTimer) { clearTimeout(this.daemonCloseTimer); this.daemonCloseTimer = null; }
      if (panel.hidden) {
        panel.replaceChildren();
        delete panel.dataset.connectorId;
        return;
      }
      panel.classList.remove('cr-fade-in');
      panel.classList.add('cr-fade-out');
      this.daemonCloseTimer = setTimeout(() => {
        this.daemonCloseTimer = null;
        panel.hidden = true;
        panel.classList.remove('cr-fade-out');
        panel.replaceChildren();
        delete panel.dataset.connectorId;
      }, 120);
    },

    async refreshDaemonStatus() {
      const panel = document.getElementById('baDaemonPanel');
      const connector = this.connectorById(this.connectorId);
      if (!panel || !connector) return;
      if (this.daemonCloseTimer) { clearTimeout(this.daemonCloseTimer); this.daemonCloseTimer = null; }
      panel.classList.remove('cr-fade-out');
      panel.hidden = false;
      panel.dataset.connectorId = connector.id;
      document.getElementById('baDaemonToggle')?.setAttribute('aria-expanded', 'true');
      panel.innerHTML = `<div class="ba-daemon__muted">${t('正在读取 daemon 状态…')}</div>`;
      this.fadeInElement(panel);
      try {
        const response = await fetch(`/api/connectors/${encodeURIComponent(connector.id)}/daemon`, { credentials: 'same-origin' });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) {
          const failure = new Error(data.message || data.error || `HTTP ${response.status}`);
          failure.code = data.code || '';
          throw failure;
        }
        this.renderDaemonPanel(connector, data);
      } catch (error) {
        const stale = /unsupported|capability|过旧/i.test(`${error.message || ''} ${error.code || ''}`);
        panel.innerHTML = `<div class="ba-daemon__head"><strong>${Dom.escapeHtml(connector.name || t('本机 daemon'))}</strong><span class="ba-daemon__state" data-tone="danger">${t('不可用')}</span><span class="ba-daemon__spacer"></span><button type="button" class="blora-button" data-variant="outline" data-size="sm" data-daemon-refresh>${t('刷新')}</button><button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-daemon-close>${t('收起')}</button></div>`
          + `<div class="ba-daemon__muted">${stale ? t('连接器版本过旧，升级并重启本机 Blora 后可读取 daemon 状态。') : t('读取 daemon 状态失败')}: ${Dom.escapeHtml(String(error.message || error))}</div>`;
        this.fadeInElement(panel);
      }
    },

    renderDaemonPanel(connector, data) {
      const panel = document.getElementById('baDaemonPanel');
      if (!panel) return;
      const esc = Dom.escapeHtml;
      const connected = data.connector?.connected === true;
      const stateText = connected ? t('在线') : t('离线');
      const tone = connected ? 'normal' : 'danger';
      const uptime = this.formatUptime(Number(data.uptimeMs || 0));
      const total = Number(data.sessions?.total || 0);
      const running = Number(data.sessions?.running || 0);
      const version = data.version ? `v${esc(String(data.version))}` : '-';
      const pid = Number(data.pid || 0) || '-';
      const connectorState = data.connector?.state ? esc(String(data.connector.state)) : '-';
      const lastHeartbeat = data.connector?.lastHeartbeatAt ? esc(String(data.connector.lastHeartbeatAt)) : '-';
      const lastError = data.connector?.lastError ? esc(String(data.connector.lastError)) : '';
      const replaced = data.binaryReplaced === true
        ? `<div class="ba-daemon__warn">${t('磁盘上的 Blora 二进制已更新，当前 daemon 仍在运行旧版本，重启后生效。')}</div>`
        : '';
      const errorRow = lastError ? `<span>${t('最近错误')}</span><span class="ba-daemon__error">${lastError}</span>` : '';
      panel.innerHTML = `<div class="ba-daemon__head"><strong>${esc(connector.name || data.connector?.name || t('本机 daemon'))}</strong><span class="ba-daemon__state" data-tone="${tone}">${stateText}</span><span class="ba-daemon__spacer"></span><button type="button" class="blora-button" data-variant="outline" data-size="sm" data-daemon-refresh>${t('刷新')}</button><button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-daemon-close>${t('收起')}</button></div>`
        + replaced
        + `<div class="ba-daemon__grid">`
        + `<span>${t('版本')}</span><span>${version} · PID ${esc(String(pid))}</span>`
        + `<span>${t('运行时长')}</span><span>${esc(uptime)}</span>`
        + `<span>${t('活跃运行')}</span><span>${running} · ${t('会话总数')} ${total}</span>`
        + `<span>${t('连接状态')}</span><span>${connectorState} · ${t('最后心跳')} ${lastHeartbeat}</span>`
        + errorRow
        + `</div>`;
      this.fadeInElement(panel);
    },

    formatUptime(ms) {
      if (!Number.isFinite(ms) || ms <= 0) return '-';
      const totalSeconds = Math.floor(ms / 1000);
      const days = Math.floor(totalSeconds / 86400);
      const hours = Math.floor((totalSeconds % 86400) / 3600);
      const minutes = Math.floor((totalSeconds % 3600) / 60);
      const seconds = totalSeconds % 60;
      if (days) return `${days}d ${hours}h ${minutes}m`;
      if (hours) return `${hours}h ${minutes}m`;
      if (minutes) return `${minutes}m ${seconds}s`;
      return `${seconds}s`;
    },

    async openConnectorManager() {
      if (typeof Dialog === 'undefined') return;
      const escape = Dom.escapeHtml;
      const scope = 'connector.manage';
      const defaultName = navigator.platform || 'my-computer';
      const modal = Dialog.showModal({
        title: t('本地连接器'),
        width: 720,
        content: `<div class="ba-connector-management">
          <div class="ba-devices-bar">
            <strong data-device-count></strong>
            <button type="button" class="blora-button" data-variant="outline" data-size="sm" data-refresh-devices>${t('刷新')}</button>
            <button type="button" class="blora-button" data-variant="primary" data-size="sm" data-add-device aria-expanded="false">${t('添加设备')}</button>
          </div>
          <div class="ba-connector-pairing__head">
            <span class="ba-connector-sudo" data-sudo-state></span>
            <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-sudo-exit hidden>${t('退出 sudo')}</button>
          </div>
          <div role="status" data-device-feedback></div>
          <div class="ba-connector-pairing" hidden>
            <p data-pairing-hint>${t('生成配对码前需要完成一次二次验证。')}</p>
            <div class="form-group">
              <label for="baConnectorName">${t('设备名称')}</label>
              <input id="baConnectorName" class="blora-input input" maxlength="100" autocomplete="off" value="${escape(defaultName)}">
            </div>
            <button type="button" class="blora-button" data-variant="primary" data-generate-pairing>${t('生成配对码')}</button>
            <div data-pairing-result></div>
          </div>
          <div class="ba-connector-list" data-connector-list></div>
        </div>`,
        footer: `<button type="button" class="blora-button" data-variant="outline" data-connector-close>${t('关闭')}</button>`,
      });
      const element = modal.element;
      const list = element.querySelector('[data-connector-list]');
      const resultHost = () => element.querySelector('[data-pairing-result]');
      let sudoInfo = { active: false, methods: [] };
      let sudoTimer = null;
      let resultTimer = null;
      let statusTimer = null;
      let closed = false;
      const clearTimers = () => {
        closed = true;
        for (const timer of [sudoTimer, resultTimer, statusTimer]) if (timer) clearInterval(timer);
        sudoTimer = null;
        resultTimer = null;
        statusTimer = null;
      };
      element.addEventListener('blora-close', clearTimers, { once: true });
      element.querySelector('[data-connector-close]')?.addEventListener('click', () => element.close('close'));

      const pairing = element.querySelector('.ba-connector-pairing');
      const add = element.querySelector('[data-add-device]');
      const feedback = element.querySelector('[data-device-feedback]');
      const showForm = open => {
        pairing.hidden = !open;
        add.setAttribute('aria-expanded', String(open));
        add.textContent = open ? t('收起配对') : t('添加设备');
      };
      add.onclick = () => {
        showForm(pairing.hidden);
        if (!pairing.hidden) element.querySelector('#baConnectorName').select();
      };
      const render = () => {
        const devices = this.connectors.filter(device => device.status === 'active');
        const current = device => this.runLocation === 'local' && device.id === this.connectorId;
        const rank = device => current(device) ? 0 : device.online ? 1 : 2;
        devices.sort((a, b) => rank(a) - rank(b));
        element.querySelector('[data-device-count]').textContent = `${t('在线')} ${devices.filter(d => d.online).length} / ${devices.length}`;
        if (!devices.length) {
          setHTML(list, `<p>${t('暂无已配对设备')}</p>`);
          return;
        }
        setHTML(list, devices.map(connector => {
          const rotation = connector.rotationPending
            ? `<small class="ba-connector-rotation" data-rotation-expires="${Number(new Date(connector.rotationExpiresAt).getTime()) || ''}">${t('等待新设备配对')} · ${escape(BloraStepUp.formatRemaining((Number(new Date(connector.rotationExpiresAt).getTime()) || 0) - Date.now()))}</small>`
            : '';
          const id = escape(connector.id);
          const seen = connector.lastSeenAt && new Date(connector.lastSeenAt).toLocaleString();
          const info = [connector.version, !connector.online && seen && `${t('上次连接')} ${seen}`, connector.tokenPrefix].filter(Boolean).join(' · ');
          const isCloudSandbox = Boolean(connector.isCloudSandbox || connector.source === 'cloud-worker');
          return `<article class="ba-connector-card" data-connector-id="${id}" data-current="${current(connector)}">
            <div><strong>${escape(connector.name)}</strong>
              <span class="ba-connector-online" data-online="${!!connector.online}">${connector.online ? t('在线') : t('离线')}</span>
              <small>${escape(info)}</small>${rotation}</div>
            <div class="ba-connector-card__actions">
              ${current(connector) ? `<span class="blora-tag">${t('当前设备')}</span>` : connector.online ? `<button type="button" class="blora-button" data-variant="secondary" data-size="sm" data-use-device="${id}" ${this.streaming ? 'disabled' : ''}>${t('切换到此设备')}</button>` : ''}
              ${isCloudSandbox
                ? `<span class="blora-tag">${t('云端沙箱 · 不可移除')}</span>`
                : `<button type="button" class="blora-button" data-variant="danger" data-size="sm" data-revoke="${id}">${t('移除')}</button>
                  <details><summary>${t('管理')}</summary>
                    <button type="button" class="blora-button" data-variant="outline" data-size="sm" data-rotate="${id}">${t('轮换')}</button>
                  </details>`}
            </div></article>`;
        }).join(''));
      };

      const refreshSudo = async () => {
        try {
          sudoInfo = await BloraStepUp.getMethods(scope);
        } catch (_) {
          sudoInfo = { active: false, methods: [] };
        }
        if (closed) return { active: false };
        const state = sudoInfo.sudo?.active ? sudoInfo.sudo : { active: false };
        const stateHost = element.querySelector('[data-sudo-state]');
        const hint = element.querySelector('[data-pairing-hint]');
        const exit = element.querySelector('[data-sudo-exit]');
        if (sudoTimer) { clearInterval(sudoTimer); sudoTimer = null; }
        if (state.active) {
          stateHost.dataset.active = 'true';
          stateHost.textContent = `${t('sudo 已开启，剩余')} ${BloraStepUp.formatRemaining(state.expiresAt - Date.now())}`;
          exit.hidden = false;
          hint.textContent = t('当前处于 sudo 模式，生成配对码、轮换或撤销无需再次验证。');
          sudoTimer = setInterval(() => {
            const remaining = Number(state.expiresAt) - Date.now();
            if (remaining <= 0) {
              if (sudoTimer) clearInterval(sudoTimer);
              sudoTimer = null;
              refreshSudo();
              return;
            }
            stateHost.textContent = `${t('sudo 已开启，剩余')} ${BloraStepUp.formatRemaining(remaining)}`;
          }, 1000);
        } else {
          stateHost.dataset.active = 'false';
          stateHost.textContent = '';
          exit.hidden = true;
          hint.textContent = (sudoInfo.methods && sudoInfo.methods.length)
            ? t('生成配对码前需要完成一次二次验证。')
            : t('请先在安全设置中启用双重认证或注册通行密钥。');
        }
        return state;
      };

      const ensureSudo = async () => {
        try {
          await BloraStepUp.ensureSudo(scope);
          await refreshSudo();
          return true;
        } catch (error) {
          if (error?.code !== 'step_up_cancelled') feedback.textContent = error.message || t('二次验证失败');
          return false;
        }
      };

      const postWithSudo = async (url, body) => {
        const sendWithHeaders = async () => fetch(url, {
          method: 'POST', credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify(body || {}),
        });
        let response = await sendWithHeaders();
        let data = await response.json().catch(() => ({}));
        if (BloraStepUp.isStepUpRequired(response, data)) {
          if (!(await ensureSudo())) return null;
          response = await sendWithHeaders();
          data = await response.json().catch(() => ({}));
        }
        if (!response.ok) throw new Error(data.error || t('操作失败'));
        return data;
      };

      const commandFor = (data, name) => {
        const origin = /^http:\/\/localhost(?::\d+)?$/.test(location.origin)
          ? location.origin.replace('localhost', '127.0.0.1')
          : location.origin;
        return `blora-connector pair --server ${origin} --code ${data.code} --name ${name}`;
      };

      const pollingStatus = async (pairingId, statusHost, expiresAt) => {
        if (closed) return;
        try {
          const response = await fetch(`/api/connectors/pairings/${encodeURIComponent(pairingId)}`, { credentials: 'same-origin' });
          const data = response.ok ? await response.json() : {};
          if (closed) return;
          if (data.status === 'paired') {
            if (statusTimer) clearInterval(statusTimer);
            if (resultTimer) clearInterval(resultTimer);
            statusTimer = null;
            resultTimer = null;
            setHTML(statusHost, `<span class="ba-pairing-status" data-tone="success">${t('配对完成')}${data.connector?.name ? ` · ${escape(data.connector.name)}` : ''}</span>`);
            await this.loadConnectors();
            render();
          } else if (data.status === 'expired' || Date.now() >= expiresAt) {
            if (statusTimer) clearInterval(statusTimer);
            if (resultTimer) clearInterval(resultTimer);
            statusTimer = null;
            resultTimer = null;
            statusHost.textContent = t('配对码已过期');
          }
        } catch (_) {}
      };

      const showPairing = (data, name) => {
        showForm(true);
        pairing.scrollIntoView({ block: 'nearest' });
        if (resultTimer) clearInterval(resultTimer);
        if (statusTimer) clearInterval(statusTimer);
        resultTimer = null;
        statusTimer = null;
        const expiresAt = Number(new Date(data.expiresAt).getTime()) || (Date.now() + 10 * 60_000);
        setHTML(resultHost(), `<div class="ba-pairing-result">
          <div class="ba-pairing-result__head"><code>${escape(data.code)}</code><span data-pairing-countdown>${escape(BloraStepUp.formatRemaining(expiresAt - Date.now()))}</span></div>
          <p>${t('10 分钟内有效。连接器 token 不会写入浏览器存储。')}</p>
          <pre><code>${escape(commandFor(data, name))}</code></pre>
          <p class="ba-pairing-status" data-pairing-status>${t('等待本机配对…')}</p>
        </div>`);
        const statusHost = resultHost().querySelector('[data-pairing-status]');
        const countdown = resultHost().querySelector('[data-pairing-countdown]');
        resultTimer = setInterval(() => {
          const remaining = expiresAt - Date.now();
          if (countdown) countdown.textContent = BloraStepUp.formatRemaining(Math.max(0, remaining));
          if (remaining <= 0 && resultTimer) { clearInterval(resultTimer); resultTimer = null; }
        }, 1000);
        if (data.pairingId) {
          statusTimer = setInterval(() => pollingStatus(data.pairingId, statusHost, expiresAt), 4000);
          pollingStatus(data.pairingId, statusHost, expiresAt);
        }
      };

      const refresh = element.querySelector('[data-refresh-devices]');
      const reload = async () => {
        refresh.disabled = true;
        feedback.textContent = '';
        try {
          if (!await this.loadConnectors(true)) feedback.textContent = t('刷新失败，请重试');
          if (!closed) render();
        } finally { refresh.disabled = false; }
      };
      refresh.onclick = reload;
      render();

      element.querySelector('[data-generate-pairing]')?.addEventListener('click', async () => {
        const status = resultHost();
        const name = element.querySelector('#baConnectorName')?.value.trim() || '';
        if (!name) { setHTML(status, `<span data-tone="danger">${t('请输入设备名称')}</span>`); return; }
        status.textContent = t('正在生成...');
        try {
          if (!(await ensureSudo())) { status.textContent = ''; return; }
          status.textContent = t('正在生成...');
          const data = await postWithSudo('/api/connectors/pairing', { name });
          if (!data) { status.textContent = ''; return; }
          showPairing(data, data.name || name);
        } catch (error) { setHTML(status, `<span data-tone="danger">${escape(error.message)}</span>`); }
      });

      element.querySelector('[data-sudo-exit]')?.addEventListener('click', async () => {
        try {
          await fetch('/api/security/sudo', {
            method: 'DELETE', credentials: 'same-origin',
            headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          });
        } catch (_) {}
        await refreshSudo();
      });

      list.addEventListener('click', async (event) => {
        const use = event.target.closest('[data-use-device]');
        if (use) {
          if (this.streaming || !this.connectorById(use.dataset.useDevice)?.online) return;
          element.close('switch');
          await this.selectRunLocation(`local:${use.dataset.useDevice}`);
          return;
        }
        const revoke = event.target.closest('[data-revoke]');
        const rotate = event.target.closest('[data-rotate]');
        if (!revoke && !rotate) return;
        const id = (revoke || rotate).dataset.revoke || (revoke || rotate).dataset.rotate;
        const connector = this.connectorById(id);
        if (!connector || connector.isCloudSandbox || connector.source === 'cloud-worker') return;
        if (revoke && !await Dialog.confirm(t('移除设备'), `${escape(connector.name)}：${t('连接将断开，再次使用需要重新配对。')}`, { danger: true, confirmText: t('移除') })) return;
        if (closed || !(await ensureSudo())) return;
        try {
          if (revoke) {
            await postWithSudo(`/api/connectors/${encodeURIComponent(id)}/revoke`, {});
            await this.loadConnectors();
            if (this.runLocation === 'local' && this.connectorId === id) {
              await this.selectRunLocation('cloud');
            }
            render();
            return;
          }
          const data = await postWithSudo(`/api/connectors/${encodeURIComponent(id)}/rotate`, { name: connector?.name });
          if (!data) return;
          await this.loadConnectors();
          render();
          showPairing(data, data.name || connector?.name || defaultName);
        } catch (error) { feedback.textContent = error.message; }
      });
      await Promise.all([reload(), refreshSudo()]);
      if (!closed && add.getAttribute('aria-expanded') === 'false' && !this.connectors.some(c => c.status === 'active')) showForm(true);
    },

    async openConnectCenter(initialAction = '') {
      if (typeof Dialog === 'undefined') return;
      if (this._connectCenterOpening) return;
      if (this._connectCenterModal) return;
      this._connectCenterOpening = true;
      try { await window.customElements?.whenDefined?.('blora-dialog'); } catch (_) {}
      this._connectCenterOpening = false;
      const escape = Dom.escapeHtml;
      const page = this;
      const modal = Dialog.showModal({
        title: t('连接 CrewRouter'),
        width: 680,
        content: `<div class="ba-connect-center" data-connect-root>
          <div class="ba-connect-notice" data-connect-notice role="status" aria-live="polite" hidden></div>
          <section class="ba-connect-card">
            <div class="ba-connect-card__head"><strong>${t('模型接入')}</strong></div>
            <div class="ba-connect-status" data-connect-model-status role="status"></div>
            <p class="ba-connect-hint">${t('配置本机调用模型使用的 CrewRouter 服务；用 CrewRouter 登录可同时启用模型调用与远程连接。')}</p>
            <div class="ba-connect-actions" data-connect-model-actions></div>
            <div class="ba-connect-panel" data-connect-model-panel hidden></div>
          </section>
          <section class="ba-connect-card">
            <div class="ba-connect-card__head"><strong>${t('远程连接')}</strong></div>
            <div class="ba-connect-status" data-connect-remote-status role="status"></div>
            <div class="ba-connect-detail" data-connect-remote-detail></div>
            <p class="ba-connect-hint">${t('将本机 Blora 作为连接器接入 CrewRouter，之后即可在其他设备的网页端选择本机运行。')}</p>
            <div class="ba-connect-actions" data-connect-remote-actions></div>
            <div class="ba-connect-panel" data-connect-remote-panel hidden></div>
          </section>
          <section class="ba-connect-card" data-connect-github-section>
            <div class="ba-connect-card__head"><strong>${t('GitHub Actions 集成')}</strong></div>
            <div class="ba-connect-status" data-connect-github-status role="status">${t('未检查工作流文件（.github/workflows/blora.yml）')}</div>
            <p class="ba-connect-hint">${t('在当前工作区生成 blora github install 等价的工作流：支持 CrewRouter OIDC（免仓库 Secret，10 分钟令牌自动续期）或仓库 API Key 模式。')}</p>
            <div class="ba-connect-actions">
              <button type="button" class="blora-button" data-variant="outline" data-size="sm" data-gh-act="toggle">${t('配置 GitHub 工作流')}</button>
              <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-gh-act="reload">${t('重新读取')}</button>
            </div>
            <div class="ba-connect-panel" data-connect-github-panel hidden></div>
          </section>
        </div>`,
        footer: `<button type="button" class="blora-button" data-variant="outline" data-connect-close>${t('关闭')}</button>`,
      });
      const element = modal.element;
      this._connectCenterModal = modal;

      let closed = false;
      let cleaned = false;
      let modelLoaded = false;
      let model = { connected: false, base_url: null, has_api_key: false };
      let remote = null;
      let starTick = 0;
      let activeModelPanel = '';
      let activeRemotePanel = false;
      let oauthRunId = 0;
      let oauthSession = null;
      let modelActionSignature = '';
      let remoteActionSignature = '';
      let remoteDetailSignature = '';
      const followUpTimers = new Set();

      const q = selector => element.querySelector(selector);
      const later = (fn, ms) => {
        const timer = setTimeout(() => {
          followUpTimers.delete(timer);
          if (!closed) fn();
        }, ms);
        followUpTimers.add(timer);
        return timer;
      };

      const request = async (path, options = {}) => {
        const headers = await this.csrfHeaders({
          ...(options.body ? { 'Content-Type': 'application/json' } : {}),
          ...(options.headers || {}),
        });
        const response = await fetch(path, { credentials: 'same-origin', ...options, headers });
        const text = await response.text();
        let data = null;
        if (text) {
          try { data = JSON.parse(text); } catch (_) { data = null; }
        }
        if (!response.ok) {
          const rawMessage = (data && typeof data === 'object' && (data.message || data.error)) || text.trim();
          const message = (response.status === 403 || rawMessage === 'forbidden')
            ? t('当前 daemon 已开启访问令牌鉴权，Web 连接接口拒绝访问')
            : (rawMessage || `HTTP ${response.status}`);
          const error = new Error(message);
          error.status = response.status;
          throw error;
        }
        return data;
      };

      const showNotice = (text, tone = 'normal') => {
        const notice = q('[data-connect-notice]');
        if (!notice) return;
        notice.hidden = false;
        notice.dataset.tone = tone;
        notice.textContent = text;
      };

      const setPanelError = (selector, message) => {
        const box = q(selector);
        if (!box) return;
        box.hidden = !message;
        box.textContent = message || '';
      };

      const withBusy = async (button, busyText, task) => {
        const previousDisabled = button?.disabled;
        const previousHtml = button?.innerHTML;
        if (button) {
          button.disabled = true;
          button.innerHTML = `<span data-connect-star>${bloraStar(starTick)}</span> ${escape(busyText)}`;
        }
        try {
          return await task();
        } finally {
          if (button && !closed) {
            button.disabled = !!previousDisabled;
            button.innerHTML = previousHtml || '';
          }
        }
      };

      const modelActions = () => {
        if (!model.connected) {
          return [
            { act: 'model-login', label: t('用 CrewRouter 登录'), variant: 'primary' },
            { act: 'model-key', label: t('使用 API Key 配置模型'), variant: 'outline' },
          ];
        }
        return [
          { act: 'model-browse', label: t('浏览模型库'), variant: 'outline' },
          { act: 'model-key', label: t('更换 API Key / 重新配置'), variant: 'outline' },
          { act: 'model-login', label: t('重新用 CrewRouter 登录'), variant: 'outline' },
          { act: 'model-disconnect', label: t('断开模型接入'), variant: 'danger' },
        ];
      };

      const remoteActions = () => {
        if (!remote?.paired) {
          return [
            { act: 'remote-pair', label: t('配对 CrewRouter'), variant: 'primary' },
            { act: 'remote-refresh', label: t('刷新状态'), variant: 'outline' },
          ];
        }
        return [
          { act: 'remote-reconnect', label: remote.connected ? t('重新连接') : t('立即重连'), variant: 'primary' },
          { act: 'remote-pair', label: t('重新配对 CrewRouter'), variant: 'outline' },
          { act: 'remote-refresh', label: t('刷新状态'), variant: 'outline' },
          { act: 'remote-unpair', label: t('注销本地凭据'), variant: 'danger' },
        ];
      };

      const renderModel = (force = false) => {
        const statusHost = q('[data-connect-model-status]');
        const actionsHost = q('[data-connect-model-actions]');
        if (!statusHost || !actionsHost) return;
        const signature = JSON.stringify([modelLoaded, model.connected, model.has_api_key]);
        if (!force && signature === modelActionSignature) return;
        modelActionSignature = signature;
        if (!modelLoaded) {
          statusHost.innerHTML = `<span data-connect-star>${bloraStar(starTick)}</span> ${escape(t('正在读取模型配置…'))}`;
        } else if (model.connected) {
          const modeText = model.has_api_key ? 'API Key' : t('OAuth 登录');
          statusHost.innerHTML = `<span class="ba-connect-badge" data-tone="normal">${t('已连接')}</span><span class="ba-connect-status__detail">${escape(model.base_url || '')} · ${escape(modeText)}</span>`;
        } else {
          statusHost.innerHTML = `<span class="ba-connect-badge" data-tone="muted">${t('未连接')}</span><span class="ba-connect-status__detail">${escape(t('尚未接入 CrewRouter 模型服务'))}</span>`;
        }
        actionsHost.innerHTML = modelActions().map(item =>
          `<button type="button" class="blora-button" data-variant="${item.variant}" data-size="sm" data-act="${item.act}">${escape(item.label)}</button>`
        ).join('');
      };

      const remoteBadge = () => {
        if (!remote) return { tone: 'busy', label: t('正在读取连接器状态…'), busy: true };
        const state = String(remote.state || (remote.paired ? 'offline' : 'unpaired'));
        if (remote.paired && (remote.connected || state === 'online')) return { tone: 'normal', label: t('在线'), busy: false };
        if (state === 'connecting') return { tone: 'busy', label: t('连接中'), busy: true };
        if (state === 'reconnecting') {
          const attempt = Number(remote.reconnectAttempt || 0);
          return { tone: 'busy', label: attempt > 0 ? `${t('重连中')}（${t('第')} ${attempt} ${t('次尝试')}）` : t('重连中'), busy: true };
        }
        if (state === 'revoked') return { tone: 'danger', label: t('凭据已失效'), busy: false };
        if (state === 'error') return { tone: 'danger', label: t('连接异常'), busy: false };
        if (state === 'paused') return { tone: 'muted', label: t('已暂停'), busy: false };
        if (remote.paired) return { tone: 'danger', label: t('离线'), busy: false };
        return { tone: 'muted', label: t('未配对'), busy: false };
      };

      const formatWhen = (value) => {
        if (!value) return '';
        const date = new Date(value);
        return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString();
      };

      const renderRemote = (force = false) => {
        const statusHost = q('[data-connect-remote-status]');
        const detailHost = q('[data-connect-remote-detail]');
        const actionsHost = q('[data-connect-remote-actions]');
        if (!statusHost || !detailHost || !actionsHost) return;
        const actionSignature = JSON.stringify([!!remote?.paired, !!remote?.connected]);
        const detailSignature = remote ? JSON.stringify(remote) : 'none';
        if (force || detailSignature !== remoteDetailSignature) {
          remoteDetailSignature = detailSignature;
          const badge = remoteBadge();
          statusHost.innerHTML = `<span class="ba-connect-badge" data-tone="${badge.tone}">${badge.busy ? `<span data-connect-star>${bloraStar(starTick)}</span> ` : ''}${escape(badge.label)}</span>`
            + (remote?.server || remote?.wsUrl ? `<span class="ba-connect-status__detail">${escape(remote.server || remote.wsUrl)}</span>` : '');
          if (!remote || (!remote.paired && !remote.lastError)) {
            detailHost.innerHTML = '';
          } else {
            const rows = [];
            const add = (label, value, danger = false) => {
              if (value === undefined || value === null || value === '') return;
              rows.push(`<span>${escape(label)}</span><span${danger ? ' class="ba-connect-error"' : ''}>${escape(String(value))}</span>`);
            };
            add(t('设备名称'), remote.name);
            add('Connector ID', remote.connectorId);
            add('Token', remote.tokenPreview);
            add(t('最近心跳'), formatWhen(remote.lastHeartbeatAt));
            add(t('配置文件'), remote.configPath);
            add(t('最近错误'), remote.lastError, true);
            detailHost.innerHTML = `<div class="ba-connect-detail__grid">${rows.join('')}</div>`;
          }
        }
        if (force || actionSignature !== remoteActionSignature) {
          remoteActionSignature = actionSignature;
          actionsHost.innerHTML = remoteActions().map(item =>
            `<button type="button" class="blora-button" data-variant="${item.variant}" data-size="sm" data-act="${item.act}">${escape(item.label)}</button>`
          ).join('');
        }
      };

      const loadModel = async () => {
        model = await request('/api/crewrouter/connection');
        modelLoaded = true;
        renderModel();
      };

      const loadRemote = async () => {
        remote = await request('/api/connector/status');
        renderRemote();
      };

      const defaultServer = () => model.base_url || remote?.server || 'https://crewrouter.com';

      const closeModelPanel = () => {
        oauthRunId++;
        if (oauthSession?.timer) clearTimeout(oauthSession.timer);
        oauthSession = null;
        activeModelPanel = '';
        const panel = q('[data-connect-model-panel]');
        if (panel) { panel.hidden = true; panel.innerHTML = ''; }
      };

      const closeRemotePanel = () => {
        activeRemotePanel = false;
        const panel = q('[data-connect-remote-panel]');
        if (panel) { panel.hidden = true; panel.innerHTML = ''; }
      };

      const scheduleOAuthPoll = (session, delay) => {
        session.timer = setTimeout(() => pollOAuth(session), delay);
      };

      const finishOAuth = async (session, statusText, tone = 'normal') => {
        if (session.timer) clearTimeout(session.timer);
        if (oauthSession === session) oauthSession = null;
        const statusEl = q('[data-oauth-status]');
        if (statusEl && session.run === oauthRunId && !closed) {
          statusEl.textContent = statusText;
          statusEl.dataset.tone = tone === 'danger' ? 'danger' : tone;
        }
      };

      async function pollOAuth(session) {
        if (closed || oauthSession !== session || session.run !== oauthRunId) return;
        if (Date.now() >= session.deadline) {
          oauthSession = null;
          const statusEl = q('[data-oauth-status]');
          if (statusEl) statusEl.textContent = t('设备码已过期，请重新点击「开始登录」');
          return;
        }
        try {
          const result = await request('/api/crewrouter/oauth/poll', {
            method: 'POST',
            body: JSON.stringify({ base_url: session.baseUrl, device: session.device }),
          });
          if (closed || oauthSession !== session || session.run !== oauthRunId) return;
          session.failures = 0;
          if (result?.status === 'authorized') {
            if (session.timer) clearTimeout(session.timer);
            oauthSession = null;
            const lines = [t('CrewRouter 登录成功，模型接入已启用')];
            let noticeTone = 'success';
            if (result.connector) lines.push(`${t('远程连接器')}：${result.connector}`);
            if (result.connector_error) {
              lines.push(`${t('模型已连接，但远程连接器自动注册未完成')}\n${result.connector_error}\n${t('可在下方「远程连接」中手动配对。')}`);
              noticeTone = 'warning';
            }
            closeModelPanel();
            await Promise.allSettled([loadModel(), loadRemote(), page.loadModels()]);
            page.loadConnectors(true);
            showNotice(lines.join('\n'), noticeTone);
            return;
          }
          if (result?.status === 'slow_down') session.intervalMs += 5000;
          scheduleOAuthPoll(session, session.intervalMs);
        } catch (error) {
          if (closed || oauthSession !== session || session.run !== oauthRunId) return;
          const status = Number(error?.status || 0);
          session.failures = (session.failures || 0) + 1;
          if ((status >= 400 && status < 500 && status !== 429) || session.failures >= 5) {
            await finishOAuth(session, `${t('授权轮询失败')}：${error.message}`, 'danger');
            return;
          }
          scheduleOAuthPoll(session, Math.min(session.intervalMs * 2, 20000));
        }
      }

      const openModelPanel = (kind) => {
        closeRemotePanel();
        closeModelPanel();
        activeModelPanel = kind;
        const panel = q('[data-connect-model-panel]');
        if (!panel) return;
        const server = defaultServer();
        if (kind === 'oauth') {
          panel.innerHTML = `<form class="ba-connect-form" data-oauth-form>
            <p class="ba-connect-hint">${t('设备码授权一次完成模型登录；若授权包含 connector:manage 权限，还会自动注册并上线本机远程连接器。')}</p>
            <div class="form-group">
              <label for="baConnectOauthServer">${t('服务端地址')}</label>
              <input id="baConnectOauthServer" class="blora-input input" type="url" data-oauth-server required autocomplete="off" value="${escape(server)}" placeholder="https://crewrouter.com">
            </div>
            <div class="ba-connect-actions">
              <button type="submit" class="blora-button" data-variant="primary" data-size="sm" data-oauth-submit>${t('开始登录')}</button>
              <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-panel-cancel>${t('收起')}</button>
            </div>
            <div class="ba-oauth-box" data-oauth-box hidden></div>
            <div class="ba-connect-panel-error" data-oauth-error role="alert" hidden></div>
          </form>`;
          panel.hidden = false;
          const form = panel.querySelector('[data-oauth-form]');
          const box = panel.querySelector('[data-oauth-box]');
          form.addEventListener('submit', async (event) => {
            event.preventDefault();
            setPanelError('[data-oauth-error]', '');
            const baseUrl = form.querySelector('[data-oauth-server]')?.value.trim().replace(/\/+$/, '') || '';
            if (!/^https?:\/\//i.test(baseUrl)) {
              setPanelError('[data-oauth-error]', t('请输入以 http:// 或 https:// 开头的服务端地址'));
              return;
            }
            const submit = form.querySelector('[data-oauth-submit]');
            try {
              await withBusy(submit, t('正在申请设备码…'), async () => {
                oauthRunId++;
                const run = oauthRunId;
                if (oauthSession?.timer) clearTimeout(oauthSession.timer);
                oauthSession = null;
                const device = await request('/api/crewrouter/oauth/device', {
                  method: 'POST',
                  body: JSON.stringify({ base_url: baseUrl }),
                });
                if (closed || run !== oauthRunId) return;
                const verifyUrl = device.verification_uri_complete || device.verification_uri;
                box.hidden = false;
                box.innerHTML = `
                  <p class="ba-connect-hint">${t('在浏览器打开授权页并确认下面的验证码；验证通过后此窗口会自动完成接入。')}</p>
                  <div class="ba-connect-code-row">
                    <code class="ba-connect-user-code">${escape(device.user_code || '')}</code>
                    <button type="button" class="blora-button" data-variant="outline" data-size="sm" data-oauth-copy>${t('复制验证码')}</button>
                    <button type="button" class="blora-button" data-variant="secondary" data-size="sm" data-oauth-open>${t('打开授权页')}</button>
                  </div>
                  <p class="ba-connect-link"><a href="${escape(verifyUrl || '')}" target="_blank" rel="noopener noreferrer">${escape(verifyUrl || '')}</a></p>
                  <div class="ba-connect-live" data-oauth-status><span data-connect-star>${bloraStar(starTick)}</span> <span data-oauth-waiting>${t('等待浏览器授权完成…')}</span></div>
                  <div class="ba-connect-actions"><button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-oauth-stop>${t('取消等待')}</button></div>`;
                const session = {
                  run,
                  baseUrl,
                  device,
                  timer: null,
                  deadline: Date.now() + Math.max(60, Number(device.expires_in) || 600) * 1000,
                  intervalMs: Math.max(2, Number(device.interval) || 5) * 1000,
                  failures: 0,
                };
                oauthSession = session;
                scheduleOAuthPoll(session, session.intervalMs);
                box.querySelector('[data-oauth-copy]')?.addEventListener('click', async () => {
                  try {
                    await navigator.clipboard.writeText(device.user_code || '');
                    window.app?.showToast?.(t('验证码已复制'), 'success');
                  } catch (_) {
                    showNotice(`${t('验证码')}：${device.user_code || ''}`, 'normal');
                  }
                });
                box.querySelector('[data-oauth-open]')?.addEventListener('click', () => {
                  if (verifyUrl) window.open(verifyUrl, '_blank', 'noopener,noreferrer');
                });
                box.querySelector('[data-oauth-stop]')?.addEventListener('click', () => {
                  if (oauthSession === session) {
                    if (session.timer) clearTimeout(session.timer);
                    oauthSession = null;
                  }
                  const statusEl = box.querySelector('[data-oauth-status]');
                  if (statusEl) statusEl.textContent = t('已停止等待本次授权，可重新点击「开始登录」');
                });
              });
            } catch (error) {
              setPanelError('[data-oauth-error]', error.message || String(error));
            }
          });
        } else {
          panel.innerHTML = `<form class="ba-connect-form" data-apikey-form>
            <div class="form-group">
              <label for="baConnectApiServer">${t('服务端地址')}</label>
              <input id="baConnectApiServer" class="blora-input input" type="url" data-apikey-server required autocomplete="off" value="${escape(server)}" placeholder="https://crewrouter.com">
            </div>
            <div class="form-group">
              <label for="baConnectApiKey">${t('API Key')}</label>
              <input id="baConnectApiKey" class="blora-input input" type="password" data-apikey-value required autocomplete="off" placeholder="${escape(t('输入 CrewRouter API Key'))}">
            </div>
            <p class="ba-connect-hint">${t('保存前会验证实例连通性、模型列表及本人 Key 权限（需要 keys.read 与 keys.secret）；凭据仅写入本机配置。')}</p>
            <div class="ba-connect-actions">
              <button type="submit" class="blora-button" data-variant="primary" data-size="sm" data-apikey-submit>${t('保存并验证')}</button>
              <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-panel-cancel>${t('收起')}</button>
            </div>
            <div class="ba-connect-panel-error" data-apikey-error role="alert" hidden></div>
          </form>`;
          panel.hidden = false;
          const form = panel.querySelector('[data-apikey-form]');
          form.addEventListener('submit', async (event) => {
            event.preventDefault();
            setPanelError('[data-apikey-error]', '');
            const baseUrl = form.querySelector('[data-apikey-server]')?.value.trim().replace(/\/+$/, '') || '';
            const apiKey = form.querySelector('[data-apikey-value]')?.value.trim() || '';
            if (!apiKey) {
              setPanelError('[data-apikey-error]', t('请输入 API Key'));
              return;
            }
            try {
              await withBusy(form.querySelector('[data-apikey-submit]'), t('正在验证…'), async () => {
                await request('/api/crewrouter/connection', {
                  method: 'POST',
                  body: JSON.stringify({ base_url: baseUrl, api_key: apiKey }),
                });
                closeModelPanel();
                await Promise.allSettled([loadModel(), this.loadModels()]);
                showNotice(t('模型接入配置已保存并验证通过'), 'success');
              });
            } catch (error) {
              setPanelError('[data-apikey-error]', error.message || String(error));
            }
          });
        }
        panel.querySelector('[data-panel-cancel]')?.addEventListener('click', closeModelPanel);
        panel.querySelector('input')?.focus();
      };

      const openPairPanel = () => {
        closeModelPanel();
        activeRemotePanel = true;
        const panel = q('[data-connect-remote-panel]');
        if (!panel) return;
        const server = remote?.server || defaultServer();
        panel.innerHTML = `<form class="ba-connect-form" data-pair-form>
          <p class="ba-connect-hint">${t('配对码在 CrewRouter 网页端的「本地连接器 → 添加设备」中生成，10 分钟内有效。')}</p>
          <div class="form-group">
            <label for="baConnectPairServer">${t('服务端地址')}</label>
            <input id="baConnectPairServer" class="blora-input input" type="url" data-pair-server required autocomplete="off" value="${escape(server)}" placeholder="https://crewrouter.com">
          </div>
          <div class="form-group">
            <label for="baConnectPairCode">${t('配对码')}</label>
            <input id="baConnectPairCode" class="blora-input input" type="text" data-pair-code required autocomplete="off" placeholder="${escape(t('粘贴一次性配对码'))}">
          </div>
          <div class="form-group">
            <label for="baConnectPairName">${t('设备名称')}</label>
            <input id="baConnectPairName" class="blora-input input" type="text" maxlength="100" data-pair-name autocomplete="off" placeholder="${escape(t('留空默认使用主机名'))}" value="${escape(remote?.name || '')}">
          </div>
          <div class="ba-connect-actions">
            <button type="submit" class="blora-button" data-variant="primary" data-size="sm" data-pair-submit>${t('完成配对并上线')}</button>
            <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-panel-cancel>${t('收起')}</button>
          </div>
          <div class="ba-connect-panel-error" data-pair-error role="alert" hidden></div>
        </form>`;
        panel.hidden = false;
        const form = panel.querySelector('[data-pair-form]');
        form.addEventListener('submit', async (event) => {
          event.preventDefault();
          setPanelError('[data-pair-error]', '');
          const pairServer = form.querySelector('[data-pair-server]')?.value.trim().replace(/\/+$/, '') || '';
          const code = form.querySelector('[data-pair-code]')?.value.trim() || '';
          const name = form.querySelector('[data-pair-name]')?.value.trim() || '';
          if (!/^https?:\/\//i.test(pairServer)) {
            setPanelError('[data-pair-error]', t('请输入以 http:// 或 https:// 开头的服务端地址'));
            return;
          }
          if (!code) {
            setPanelError('[data-pair-error]', t('配对码不能为空'));
            return;
          }
          try {
            await withBusy(form.querySelector('[data-pair-submit]'), t('正在配对…'), async () => {
              remote = await request('/api/connector/pair', {
                method: 'POST',
                body: JSON.stringify({ server: pairServer, code, ...(name ? { name } : {}) }),
              });
              renderRemote(true);
              closeRemotePanel();
              showNotice(t('配对成功，后台连接器正在上线…'), 'success');
              this.loadConnectors(true);
              later(() => loadRemote().catch(() => {}), 2000);
              later(() => loadRemote().catch(() => {}), 5000);
            });
          } catch (error) {
            setPanelError('[data-pair-error]', error.message || String(error));
          }
        });
        panel.querySelector('[data-panel-cancel]')?.addEventListener('click', closeRemotePanel);
        form.querySelector('[data-pair-code]')?.focus();
      };

      const githubState = { loaded: false, exists: false, yaml: '', instructions: '', open: false };
      const ghQuery = () => {
        const id = this.localDaemonSessionId?.() || '';
        return id ? `?session=${encodeURIComponent(id)}` : '';
      };
      const renderGithubStatus = (busy = false) => {
        const host = q('[data-connect-github-status]');
        if (!host) return;
        if (busy) {
          host.innerHTML = `<span data-connect-star>${bloraStar(starTick)}</span> ${escape(t('正在处理 GitHub 工作流…'))}`;
          return;
        }
        host.textContent = githubState.loaded
          ? (githubState.exists
            ? t('已存在 .github/workflows/blora.yml（再次写入需确认覆盖）')
            : t('尚未写入 .github/workflows/blora.yml'))
          : t('未检查工作流文件（.github/workflows/blora.yml）');
      };
      const collectGithubBody = (force = false) => {
        const panel = q('[data-connect-github-panel]');
        const val = key => panel?.querySelector(`[data-gh-field="${key}"]`)?.value?.trim() || '';
        return {
          mode: val('mode') || 'crewrouter-oidc',
          crewrouter_base_url: val('crewrouter_base_url'),
          provider: val('provider'),
          model: val('model'),
          permission: val('permission') || 'auto',
          mentions: val('mentions'),
          force,
        };
      };
      const renderGithubPanel = config => {
        const panel = q('[data-connect-github-panel]');
        if (!panel) return;
        const cfg = config || {};
        const mode = cfg.mode || 'crewrouter-oidc';
        panel.innerHTML = `<form class="ba-connect-form" data-gh-form>
          <div class="form-group">
            <label>${t('鉴权模式')}</label>
            <select class="blora-input input" data-gh-field="mode">
              <option value="crewrouter-oidc"${mode === 'crewrouter-oidc' ? ' selected' : ''}>CrewRouter OIDC（推荐，免 Secret）</option>
              <option value="api-key"${mode === 'api-key' ? ' selected' : ''}>仓库 API Key（GitHub Secret）</option>
            </select>
          </div>
          <div class="form-group" data-gh-oidc-group>
            <label>${t('CrewRouter 服务地址（留空则使用当前模型接入地址）')}</label>
            <input class="blora-input input" type="url" data-gh-field="crewrouter_base_url" value="${escape(cfg.crewrouter_base_url || model.base_url || '')}" placeholder="${escape(defaultServer())}">
          </div>
          <div class="form-group" data-gh-provider-group hidden>
            <label>${t('模型供应商 ID（api-key 模式必填，如 openai / anthropic）')}</label>
            <input class="blora-input input" data-gh-field="provider" value="${escape(cfg.provider || '')}" placeholder="openai">
          </div>
          <div class="form-group">
            <label>${t('模型（可选）')}</label>
            <input class="blora-input input" data-gh-field="model" value="${escape(cfg.model || '')}" placeholder="gpt-4.1">
          </div>
          <div class="form-group">
            <label>${t('权限模式')}</label>
            <select class="blora-input input" data-gh-field="permission">
              ${['auto', 'acceptEdits', 'default', 'plan'].map(p => `<option value="${p}"${(cfg.permission || 'auto') === p ? ' selected' : ''}>${p}</option>`).join('')}
            </select>
          </div>
          <div class="form-group">
            <label>${t('触发指令（逗号分隔）')}</label>
            <input class="blora-input input" data-gh-field="mentions" value="${escape(cfg.mentions || '/blora,/ba,@blora')}">
          </div>
          <div class="ba-connect-actions">
            <button type="button" class="blora-button" data-variant="outline" data-size="sm" data-gh-act="preview">${t('预览 YAML')}</button>
            <button type="submit" class="blora-button" data-variant="primary" data-size="sm" data-gh-act="save">${t('写入工作流文件')}</button>
            <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-gh-act="download">${t('下载 blora.yml')}</button>
            <button type="button" class="blora-button" data-variant="ghost" data-size="sm" data-gh-act="close">${t('收起')}</button>
          </div>
          <div class="ba-connect-panel-error" data-gh-error role="alert" hidden></div>
          <p class="ba-connect-hint" data-gh-instructions hidden></p>
          <pre class="ba-connect-detail" data-gh-yaml style="max-height:260px;overflow:auto;white-space:pre;user-select:all" hidden></pre>
        </form>`;
        panel.hidden = false;
        const form = panel.querySelector('[data-gh-form]');
        const syncMode = () => {
          const isOidc = form.querySelector('[data-gh-field="mode"]').value === 'crewrouter-oidc';
          form.querySelector('[data-gh-oidc-group]').hidden = !isOidc;
          form.querySelector('[data-gh-provider-group]').hidden = isOidc;
        };
        form.querySelector('[data-gh-field="mode"]').addEventListener('change', syncMode);
        syncMode();
        form.addEventListener('submit', event => {
          event.preventDefault();
          handleGithubAction('save', form.querySelector('[data-gh-act="save"]'));
        });
        if (githubState.yaml) showGithubYaml(githubState.yaml, githubState.instructions);
      };
      const showGithubYaml = (yaml, instructions) => {
        githubState.yaml = yaml || '';
        if (instructions !== undefined) githubState.instructions = instructions;
        const box = q('[data-gh-yaml]');
        if (box) { box.hidden = !githubState.yaml; box.textContent = githubState.yaml; }
        const hint = q('[data-gh-instructions]');
        if (hint && instructions !== undefined) {
          hint.hidden = !githubState.instructions;
          hint.textContent = githubState.instructions;
        }
      };
      const loadGithub = async () => {
        const data = await request(`/api/github/workflow${ghQuery()}`);
        githubState.loaded = true;
        githubState.exists = !!data.exists;
        githubState.yaml = data.yaml || '';
        renderGithubStatus();
        return data;
      };
      const handleGithubAction = async (action, trigger) => {
        try {
          if (action === 'close') {
            githubState.open = false;
            const panel = q('[data-connect-github-panel]');
            if (panel) panel.hidden = true;
            return;
          }
          if (action === 'toggle') {
            githubState.open = !githubState.open;
            if (!githubState.open) {
              const panel = q('[data-connect-github-panel]');
              if (panel) panel.hidden = true;
              return;
            }
            await withBusy(trigger, t('正在读取…'), async () => {
              const data = await loadGithub();
              renderGithubPanel(data.config);
            });
            return;
          }
          if (action === 'reload') {
            await withBusy(trigger, t('正在刷新…'), async () => {
              const data = await loadGithub();
              if (githubState.open) renderGithubPanel(data.config);
              showNotice(t('已读取最新工作流配置'), 'success');
            });
            return;
          }
          if (action === 'preview') {
            await withBusy(trigger, t('正在生成预览…'), async () => {
              setPanelError('[data-gh-error]', '');
              renderGithubStatus(true);
              try {
                const data = await request(`/api/github/workflow/preview${ghQuery()}`, {
                  method: 'POST',
                  body: JSON.stringify(collectGithubBody(false)),
                });
                showGithubYaml(data.yaml, data.instructions);
                showNotice(t('预览已生成，确认无误后点击「写入工作流文件」'), 'success');
              } finally {
                renderGithubStatus();
              }
            });
            return;
          }
          if (action === 'save') {
            await withBusy(trigger, t('正在写入…'), async () => {
              setPanelError('[data-gh-error]', '');
              renderGithubStatus(true);
              try {
                let data;
                try {
                  data = await request(`/api/github/workflow${ghQuery()}`, {
                    method: 'POST',
                    body: JSON.stringify(collectGithubBody(false)),
                  });
                } catch (error) {
                  if (error.status !== 409) throw error;
                  const ok = await Dialog.confirm(
                    t('覆盖已有工作流'),
                    t('.github/workflows/blora.yml 已存在，确认用当前配置覆盖？'),
                    { danger: true, confirmText: t('覆盖写入') },
                  );
                  if (!ok || closed) return;
                  data = await request(`/api/github/workflow${ghQuery()}`, {
                    method: 'POST',
                    body: JSON.stringify(collectGithubBody(true)),
                  });
                }
                githubState.exists = true;
                showGithubYaml(data.yaml, data.instructions);
                showNotice(t('工作流已写入 .github/workflows/blora.yml，提交并推送到 GitHub 后即可使用'), 'success');
              } catch (error) {
                setPanelError('[data-gh-error]', error.message || String(error));
                throw error;
              } finally {
                renderGithubStatus();
              }
            });
            return;
          }
          if (action === 'download') {
            if (!githubState.yaml) {
              const data = await request(`/api/github/workflow/preview${ghQuery()}`, {
                method: 'POST',
                body: JSON.stringify(collectGithubBody(false)),
              });
              showGithubYaml(data.yaml, data.instructions);
            }
            const url = URL.createObjectURL(new Blob([githubState.yaml], { type: 'text/yaml;charset=utf-8' }));
            const link = document.createElement('a');
            link.href = url;
            link.download = 'blora.yml';
            document.body.appendChild(link);
            link.click();
            link.remove();
            setTimeout(() => URL.revokeObjectURL(url), 1000);
          }
        } catch (error) {
          showNotice(error.message || String(error), 'danger');
        }
      };
      q('[data-connect-github-section]')?.addEventListener('click', event => {
        const button = event.target.closest?.('[data-gh-act]');
        if (!button || button.disabled || button.type === 'submit') return;
        handleGithubAction(button.dataset.ghAct, button);
      });

      const handleAction = async (act, trigger) => {
        try {
          if (act === 'model-login') { openModelPanel('oauth'); return; }
          if (act === 'model-key') { openModelPanel('apikey'); return; }
          if (act === 'remote-pair') { openPairPanel(); return; }
          if (act === 'model-browse') {
            await this.loadModels();
            element.close('open-models');
            await this.openModelLibrary();
            return;
          }
          if (act === 'model-disconnect') {
            const ok = await Dialog.confirm(
              t('断开模型接入'),
              t('将删除本机保存的 CrewRouter 模型凭据，远程连接器凭据保留。确认断开？'),
              { danger: true, confirmText: t('断开') },
            );
            if (!ok || closed) return;
            await withBusy(trigger, t('正在断开…'), async () => {
              await request('/api/crewrouter/connection', { method: 'DELETE' });
              closeModelPanel();
              await Promise.allSettled([loadModel(), this.loadModels()]);
              renderModel(true);
              showNotice(t('已断开模型接入'), 'success');
            });
            return;
          }
          if (act === 'remote-refresh') {
            await withBusy(trigger, t('正在刷新…'), loadRemote);
            return;
          }
          if (act === 'remote-reconnect') {
            await withBusy(trigger, t('正在发起重连…'), async () => {
              remote = await request('/api/connector/reconnect', { method: 'POST' });
              renderRemote(true);
              later(() => loadRemote().catch(() => {}), 2000);
              later(() => loadRemote().catch(() => {}), 5000);
            });
            return;
          }
          if (act === 'remote-unpair') {
            const ok = await Dialog.confirm(
              t('注销本地凭据'),
              t('将断开远程连接并删除本机保存的连接器凭据，再次远程使用需要重新配对。'),
              { danger: true, confirmText: t('注销') },
            );
            if (!ok || closed) return;
            await withBusy(trigger, t('正在注销…'), async () => {
              await request('/api/connector/pair', { method: 'DELETE' });
              closeRemotePanel();
              await loadRemote();
              this.loadConnectors(true);
              showNotice(t('已注销本地连接器凭据'), 'success');
            });
          }
        } catch (error) {
          showNotice(error.message || String(error), 'danger');
        }
      };

      element.addEventListener('click', (event) => {
        const button = event.target.closest?.('[data-act]');
        if (!button || button.disabled) return;
        handleAction(button.dataset.act, button);
      });
      element.querySelector('[data-connect-close]')?.addEventListener('click', () => element.close('close'));

      const cleanup = () => {
        if (cleaned) return;
        cleaned = true;
        closed = true;
        oauthRunId++;
        if (oauthSession?.timer) clearTimeout(oauthSession.timer);
        oauthSession = null;
        clearInterval(starTimer);
        clearInterval(statusTimer);
        for (const timer of followUpTimers) clearTimeout(timer);
        followUpTimers.clear();
        if (this._connectCenterModal === modal) this._connectCenterModal = null;
      };
      element.addEventListener('blora-close', (event) => {
        if (event.target === element) cleanup();
      });

      const starTimer = setInterval(() => {
        starTick++;
        const stars = element.querySelectorAll('[data-connect-star]');
        for (const node of stars) node.textContent = bloraStar(starTick);
        const remainingHost = element.querySelector('[data-oauth-remaining]');
        if (remainingHost && oauthSession) {
          const seconds = Math.max(0, Math.ceil((oauthSession.deadline - Date.now()) / 1000));
          remainingHost.textContent = `${seconds}s`;
        }
      }, BA_LOADER_INTERVAL);
      const statusTimer = setInterval(() => {
        if (closed || document.hidden || oauthSession) return;
        loadRemote().catch(() => {});
      }, 5000);

      renderModel(true);
      renderRemote(true);
      await Promise.allSettled([loadModel(), loadRemote()]);

      if (!closed) {
        const action = String(initialAction || '').trim().toLowerCase();
        if (action === 'login' || action === 'oauth') openModelPanel('oauth');
        else if (action === 'key' || action === 'apikey') openModelPanel('apikey');
        else if (action === 'github') handleGithubAction('toggle', q('[data-gh-act="toggle"]'));
        else if (action === 'pair' || action === 'remote') openPairPanel();
      }
    },

    sidebarModeTitle() {
      const labels = { code: 'Code 会话', work: 'Work 会话', agent: 'Agent 会话', group: 'Group 群聊' };
      return labels[this.agentMode] || '对话历史';
    },

    isGroupMode() {
      return this.agentMode === 'group'
        || !!(window.BloraGroup && typeof window.BloraGroup.isOpen === 'function' && window.BloraGroup.isOpen());
    },

    isSettingsOpen() {
      return !!(window.BloraSettings && typeof window.BloraSettings.isOpen === 'function' && window.BloraSettings.isOpen());
    },

    applySidebarChrome(view, titleText) {
      const sidebar = document.getElementById('baHistory');
      if (sidebar) sidebar.dataset.view = view;
      const top = document.getElementById('baSidebarTop');
      if (top) top.hidden = view === 'history';
      const title = document.getElementById('baHistoryTitle');
      if (title) {
        title.removeAttribute('data-i18n');
        title.textContent = titleText;
      }
      const filter = document.querySelector('#baHistory .ba-history__filter');
      if (filter) filter.hidden = view !== 'history';
      const newBtn = document.getElementById('baNew');
      if (newBtn) newBtn.hidden = view !== 'history';
    },

    renderSettingsSidebar(state) {
      if (!state) return;
      this.applySidebarChrome('settings', t('设置'));
      const list = document.getElementById('baHistoryList');
      if (list && window.BloraSettings && typeof window.BloraSettings.renderNav === 'function') {
        list.innerHTML = window.BloraSettings.renderNav(state);
      }
    },

    renderSidebar() {
      if (this.isSettingsOpen()) return;
      if (this.isGroupMode()) {
        this.renderGroupSidebar();
        return;
      }
      this.applySidebarChrome('history', this.sidebarModeTitle());
      const mode = ['code', 'work', 'agent'].includes(this.agentMode) ? this.agentMode : 'code';
      const threads = Array.isArray(this.threads) ? this.threads : [];
      const filtered = threads.filter(thread => threadMode(thread) === mode);
      this.renderHistory(
        filtered,
        item => item.title || t('本机会话'),
        item => item.workspacePath || t('本机电脑')
      );
    },

    formatSidebarTime(raw) {
      const date = new Date(raw);
      if (!Number.isFinite(date.getTime())) return '';
      try {
        return date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false });
      } catch (_) {
        return '';
      }
    },

    renderGroupSidebar() {
      const list = document.getElementById('baHistoryList');
      if (!list) return;
      this.applySidebarChrome('group', 'Group 群聊');
      const snap = (window.BloraGroup && typeof window.BloraGroup.snapshot === 'function' && window.BloraGroup.snapshot()) || {};
      const online = Boolean(snap.online);
      const groups = [
        ...((snap.groups && snap.groups.approved) || []),
        ...((snap.groups && snap.groups.pending) || []),
      ];
      const dms = (Array.isArray(this.threads) ? this.threads : []).filter(thread => imChatKind(thread.title) === 'dm');
      const groupHtml = groups.length
        ? groups.map(item => {
            const key = `${item.channelId}::${item.groupId}`;
            const approved = item.status === 'approved';
            const active = key === snap.selectedKey;
            const modeLabel = window.BloraGroup && typeof window.BloraGroup.modeLabel === 'function'
              ? window.BloraGroup.modeLabel(item.groupMode)
              : (item.groupMode || '');
            return `<button type="button" class="chat-row ba-sidebar-row ba-sidebar-group${active ? ' is-active' : ''}" data-group-key="${Dom.escapeHtml(key)}" data-channel-id="${Dom.escapeHtml(item.channelId || '')}" data-group-id="${Dom.escapeHtml(item.groupId || '')}" data-initial="${Dom.escapeHtml(Array.from(String(item.groupId || 'G'))[0] || 'G')}">
              <strong>${Dom.escapeHtml(item.groupId || '')}</strong>
              <time>${Dom.escapeHtml(approved ? '已批准' : '待批准')}</time>
              <small>${Dom.escapeHtml(item.channelId || '')} · ${Dom.escapeHtml(modeLabel)}</small>
            </button>`;
          }).join('')
        : `<p class="ba-sidebar-empty">${online ? '暂无群聊记录' : 'QQ 渠道当前未在线'}</p>`;
      const dmHtml = dms.length
        ? dms.map(item => {
            const itemId = String(item.id ?? '');
            const active = itemId && itemId === String(this.localThreadId || '');
            const title = item.title || t('私聊');
            return `<button type="button" class="chat-row ba-sidebar-row ba-sidebar-dm${active ? ' is-active' : ''}" data-initial="${Dom.escapeHtml(Array.from(String(title))[0] || 'B')}" data-id="${Dom.escapeHtml(itemId)}" data-session="${Dom.escapeHtml(item.sessionId || '')}">
              <strong>${Dom.escapeHtml(title)}</strong>
              <time>${Dom.escapeHtml(this.formatSidebarTime(item.updated_at || item.updatedAt || item.created_at || ''))}</time>
              <small>${Dom.escapeHtml(item.workspacePath || t('私聊'))}</small>
            </button>`;
          }).join('')
        : '<p class="ba-sidebar-empty">暂无私聊会话</p>';
      setHTML(list, `
        <div class="ba-sidebar-section"><span>群聊</span><small>${groups.length}</small></div>
        ${groupHtml}
        <div class="ba-sidebar-section"><span>私聊</span><small>${dms.length}</small></div>
        ${dmHtml}`);
      if (!list._baGroupSidebarClickBound) {
        list._baGroupSidebarClickBound = true;
        list.addEventListener('click', async (event) => {
          const groupBtn = event.target.closest('button[data-group-key]');
          if (!groupBtn) return;
          event.preventDefault();
          const channelId = groupBtn.dataset.channelId || '';
          const groupId = groupBtn.dataset.groupId || '';
          if (channelId && groupId && window.BloraGroup && typeof window.BloraGroup.selectGroup === 'function') {
            await window.BloraGroup.selectGroup(channelId, groupId);
          }
          this.toggleHistory(false);
        });
      }
    },

    async loadHistory() {
      const list = document.getElementById('baHistoryList');
      if (!list) return;
      if (!this.isSettingsOpen() && !this.isGroupMode() && !list.querySelector('.chat-row')) {
        setHTML(list, Array.from({ length: 4 }, () => `<div class="ba-history__skeleton" aria-hidden="true"><blora-skeleton class="ba-history__skeleton-avatar" shape="circle"></blora-skeleton><blora-skeleton style="height:14px;width:68%"></blora-skeleton><blora-skeleton style="height:12px;width:90%"></blora-skeleton></div>`).join(''));
      }
      try {
        const [threadsResponse] = await Promise.all([
          fetch('/api/connectors/threads', { credentials: 'same-origin' }),
        ]);
        const allThreads = threadsResponse.ok ? await threadsResponse.json() : [];
        this.threads = Array.isArray(allThreads)
          ? allThreads.filter(thread => thread.connectorId === this.connectorId)
          : [];
        this.renderSidebar();
      } catch (_) {
        if (!this.isSettingsOpen() && !this.isGroupMode()) {
          setHTML(list, `<blora-empty title="${t('历史加载失败')}" description="${t('请稍后重试。')}"></blora-empty>`);
        }
      }
    },

    renderHistory(items, titleOf, metaOf) {
      this._disconnectHistoryLoadMore();
      this._lastHistoryArgs = { items, titleOf, metaOf };
      const activeKey = String(this.activeId ?? '');
      const active = items.find(item => !item.unbound && String(item.id ?? '') === activeKey);
      document.getElementById('baChatName').textContent = active ? titleOf(active) : 'Blora Agent';
      const now = new Date();
      const todayKey = `${now.getFullYear()}-${now.getMonth()}-${now.getDate()}`;
      const timeFormat = this._historyTimeFormat ||= new Intl.DateTimeFormat([], { hour: '2-digit', minute: '2-digit', hour12: false });
      const dateFormat = this._historyDateFormat ||= new Intl.DateTimeFormat([], { month: 'numeric', day: 'numeric' });
      const timeCache = this._historyTimeCache ||= new Map();
      const timeOf = item => {
        const raw = item.updated_at || item.updatedAt || item.created_at || '';
        const cacheKey = `${todayKey}|${raw}`;
        const cached = timeCache.get(cacheKey);
        if (cached !== undefined) return cached;
        const date = new Date(raw);
        if (!Number.isFinite(date.getTime())) return '';
        const sameDay = date.getFullYear() === now.getFullYear()
          && date.getMonth() === now.getMonth()
          && date.getDate() === now.getDate();
        const text = sameDay ? timeFormat.format(date) : dateFormat.format(date);
        if (timeCache.size >= 256) timeCache.delete(timeCache.keys().next().value);
        timeCache.set(cacheKey, text);
        return text;
      };
      const searchEl = document.getElementById('baHistorySearch');
      if (searchEl && !searchEl.dataset.baBound) {
        searchEl.dataset.baBound = '1';
        const refilter = () => {
          if (this._lastHistoryArgs) {
            const a = this._lastHistoryArgs;
            this.renderHistory(a.items, a.titleOf, a.metaOf);
          }
        };
        searchEl.addEventListener('input', refilter);
        searchEl.addEventListener('change', refilter);
        searchEl.addEventListener('click', (e) => {
          if (e.target.closest('.blora-search__clear')) setTimeout(refilter, 0);
        });
      }
      const kw = (searchEl?.value || '').trim().toLowerCase();
      const filtered = kw
        ? items.filter(item => `${titleOf(item)} ${metaOf(item)}`.toLowerCase().includes(kw))
        : items;

      const list = document.getElementById('baHistoryList');
      if (!filtered.length) {
        const description = kw
          ? t('没有匹配的对话记录。')
          : (this.mode === 'imagine'
            ? t('管理员可以在 Manage 里把模型标成图像。')
            : t('发送后会保存在这里。'));
        setHTML(list, `<blora-empty title="${Dom.escapeHtml(kw ? t('无匹配结果') : (this.mode === 'imagine' ? t('还没有图片') : t('还没有对话')))}" description="${Dom.escapeHtml(description)}"></blora-empty>`);
        return;
      }
      const itemHtml = item => {
        const itemId = String(item.id ?? '');
        const isActive = !item.unbound && itemId === activeKey;
        const isRunning = Boolean(item.running || item.status === 'running' || (this.streaming && isActive));
        return `
        <button type="button" data-initial="${Dom.escapeHtml(Array.from(titleOf(item).trim())[0] || 'B')}" class="chat-row ba-history__item${isActive ? ' is-active' : ''}"${isRunning ? ' data-status="running"' : ''} data-id="${item.unbound ? '' : Dom.escapeHtml(itemId)}" data-session="${item.unbound ? Dom.escapeHtml(item.sessionId || '') : ''}">
          <strong>${Dom.escapeHtml(titleOf(item))}</strong><time>${Dom.escapeHtml(timeOf(item))}</time>
          <small>${Dom.escapeHtml(item.preview || metaOf(item))}</small>
        </button>
      `;
      };
      const chunkSize = watchLayout ? 24 : 120;
      const initial = filtered.slice(0, chunkSize);
      setHTML(list, initial.map(itemHtml).join(''));
      if (filtered.length > initial.length) {
        this._mountHistoryLoadMore(list, filtered, initial.length, chunkSize, itemHtml);
      }
      if (!list._baHistoryClickBound) {
        list._baHistoryClickBound = true;
        list.addEventListener('click', (event) => {
          const button = event.target.closest('button[data-id]');
          if (!button) return;
          this.toggleHistory(false);
          if (window.BloraGroup && typeof window.BloraGroup.isOpen === 'function' && window.BloraGroup.isOpen()) {
            window.BloraGroup.close(false);
          }
          const sessionId = button.dataset.session;
          if (sessionId) { this.bindLocalSession(sessionId); return; }
          const id = button.dataset.id;
          if (id) this.loadLocalThread(id);
        });
      }
    },

    _disconnectHistoryLoadMore() {
      this._historyLoadMoreObserver?.disconnect?.();
      this._historyLoadMoreObserver = null;
      if (this._historyLoadMoreScroll) {
        document.getElementById('baHistory')?.removeEventListener('scroll', this._historyLoadMoreScroll);
        this._historyLoadMoreScroll = null;
      }
      this._historyLoadMoreEl?.remove?.();
      this._historyLoadMoreEl = null;
    },

    _mountHistoryLoadMore(list, items, start, chunkSize, itemHtml) {
      const root = document.getElementById('baHistory');
      if (!root) return;
      const marker = document.createElement('div');
      marker.className = 'ba-history__load-more';
      marker.setAttribute('aria-hidden', 'true');
      list.appendChild(marker);
      this._historyLoadMoreEl = marker;
      let index = start;
      let loading = false;
      const appendNext = () => {
        if (loading || marker !== this._historyLoadMoreEl || !marker.isConnected) return;
        loading = true;
        const next = items.slice(index, index + chunkSize);
        index += next.length;
        marker.remove();
        if (next.length) list.insertAdjacentHTML('beforeend', next.map(itemHtml).join(''));
        if (index < items.length) {
          list.appendChild(marker);
          if (this._historyLoadMoreObserver) {
            this._historyLoadMoreObserver.unobserve(marker);
            this._historyLoadMoreObserver.observe(marker);
          }
        } else {
          this._disconnectHistoryLoadMore();
        }
        loading = false;
      };
      if (typeof IntersectionObserver === 'function') {
        this._historyLoadMoreObserver = new IntersectionObserver(entries => {
          if (entries.some(entry => entry.isIntersecting && entry.target === marker)) appendNext();
        }, { root, rootMargin: '240px 0px' });
        this._historyLoadMoreObserver.observe(marker);
      } else {
        const onScroll = () => {
          if (root.scrollTop + root.clientHeight >= root.scrollHeight - 240) appendNext();
        };
        this._historyLoadMoreScroll = onScroll;
        root.addEventListener('scroll', onScroll, { passive: true });
      }
    },

    async bindLocalSession(sessionId) {
      if (this._openPromise) await this._openPromise;
      let connector = this.connectorById(this.connectorId);
      if (!connector) {
        await this.loadConnectors();
        if (this.connectorId === 'local') {
          this.connectorId = this.connectorById('local')?.id
            || (this.connectors || []).find(item => item.status === 'active')?.id
            || (this.connectors || [])[0]?.id
            || this.connectorId;
        }
        this.restoreRunLocation();
        connector = this.connectorById(this.connectorId)
          || (this.connectors || []).find(item => item.status === 'active' && item.online)
          || (this.connectors || []).find(item => item.status === 'active')
          || (this.connectors || [])[0];
        if (connector && connector.id !== this.connectorId) {
          this.connectorId = connector.id;
          this.persistRunLocation();
          this.renderRunLocation();
          this.renderConnectorStatus();
        }
      }
      if (!connector) {
        this.appendError(t('未找到可用的本机连接器'));
        return;
      }
      this.setLoading(true, t('正在连接会话…'));
      try {
        const response = await fetch(`/api/connectors/${encodeURIComponent(connector.id)}/sessions/bind`, {
          method: 'POST', credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify({ sessionId }),
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok || !data.id) throw new Error(data.error || t('绑定本机会话失败'));
        await this.loadLocalThread(data.id);
      } catch (error) {
        this.appendError(error.message || t('绑定本机会话失败'));
      } finally {
        this.setLoading(false);
      }
    },

    async loadConversation(id) {
      this.setLoading(true, t('正在加载对话…'));
      try {
        const response = await fetch(`/api/conversations/${id}`, { credentials: 'same-origin' });
        if (!response.ok) return;
        const data = await response.json();
        await this.fadeThreadOut();
        this.activeId = data.id;
        this.messages = Array.isArray(data.messages) ? data.messages : [];
        this._resetThreadWindow();
        if (data.model) {
          this.setModel(data.model);
        }
        const system = document.getElementById('baSystem');
        if (system && data.system_prompt) system.value = data.system_prompt;
        this.renderThread();
        this.fadeThreadIn();
        this.loadHistory();
      } finally {
        this.setLoading(false);
      }
    },

    showImage(id) {
      const image = this.images.find(item => Number(item.id) === Number(id));
      if (!image) return;
      this.activeId = image.id;
      this._resetThreadWindow();
      const thread = document.getElementById('baThread');
      thread?.classList.toggle('ba-thread--watch', watchLayout);
      const imagePrompt = watchLayout && watchMarkdownNeedsPreview(image.prompt || '')
        ? `<div class="ba-watch-text">${Dom.escapeHtml(watchTextPreview(image.prompt || '').preview)}</div>`
        : this.renderRich(image.prompt || '');
      setHTML(thread, `
        <img class="ba-image" alt="" src="${Dom.escapeHtml(image.url)}">
        <div class="ba-bubble ba-bubble--user">${imagePrompt}</div>
      `);
      this.fadeThreadIn();
      this.loadHistory();
    },

    async loadThread(id) {
      this.setLoading(true, t('正在加载对话…'));
      try {
        const response = await fetch(`/api/agent/manage/threads/${id}`, { credentials: 'same-origin' });
        if (response.status === 404) return this.showUnavailable();
        if (!response.ok) return;
        const data = await response.json();
        await this.fadeThreadOut();
        this.activeId = data.id;
        this.messages = Array.isArray(data.messages) ? data.messages : [];
        this._resetThreadWindow();
        this.pendingApproval = data.approval && data.approval.status === 'pending' ? {
          approval_id: data.approval.id,
          id: data.approval.tool_call_id,
          name: data.approval.tool_name,
          arguments: data.approval.arguments || {},
          preview: data.approval.preview || null
        } : null;
        this.threadAttachments = Array.isArray(data.attachments) ? data.attachments : [];
        this.draftAttachments = [];
        this.renderAttachments();
        if (data.model_id) {
          this.setModel(data.model_id);
        }
        this.renderThread();
        this.fadeThreadIn();
        this.loadHistory();
      } finally {
        this.setLoading(false);
      }
    },

    async loadLocalThread(id) {
      const version = ++this.localContextVersion;
      this.stopLocalEvents();
      this.localSession = null;
      this.syncRightPanel({ switching: true });
      this.setLoading(true, t('正在加载会话…'));
      try {
        const response = await fetch(`/api/connectors/threads/${id}`, { credentials: 'same-origin' });
        if (version !== this.localContextVersion) return;
        if (!response.ok) return this.appendError(t('本机会话加载失败'));
        const data = await response.json();
        if (version !== this.localContextVersion) return;
        if (data.connectorId && data.connectorId !== this.connectorId) return this.appendError(t('该会话不属于本机'));
        await this.fadeThreadOut();
        if (version !== this.localContextVersion) return;
      this.activeId = data.id;
      this.localThreadId = data.id;
      this.localSession = { threadId: data.id, daemonSessionId: data.daemonSessionId, workspaceId: data.workspaceId };
      this._pendingRefresh = null;
      this.messages = Array.isArray(data.messages) ? data.messages : [];
      this._resetThreadWindow();
      if (data.modelId) this.setModel(data.modelId);
      this.confirmedBypassFor = null;
      this.syncLocalPermission(data.permissionMode || 'auto');
      this.localAssistant = '';
      this.localReasoning = '';
      this.localApprovals = [];
      this.localInputs = [];
      this.localRecap = null;
      this.localPlan = data.plan || null;
      this.recapOverride = null;
      try {
        const saved = localStorage.getItem(`baRecap:${this.connectorId}:${this.localThreadId}`);
        if (saved !== null) this.recapOverride = saved === 'true';
      } catch (_) {}
      this.pendingUserEchoes = [];
      const latestRun = data.latestRun;
      this.currentRequestId = latestRun?.request_id || null;
      this.currentRunId = latestRun?.run_id || null;
      this.crRunRequestId = latestRun?.status === 'running' ? (latestRun.request_id || null) : null;
      this.localSequence = Number(data.connectorSequence || 0);
      this.applyLocalRecovery({
        latestRun,
        recovery: data.recovery,
        interruptedRequestId: latestRun?.status === 'interrupted' ? (latestRun.request_id || data.recovery?.requestId || null) : null,
        replacementRequestId: data.recovery?.confirmedReplacementRequestId || latestRun?.recovery_replacement_request_id || null,
        pendingReplacementRequestId: data.recovery?.pendingReplacementRequestId || null,
        reviewedAt: data.recovery?.reviewedAt || latestRun?.reviewed_at || null,
        reviewReady: !!(data.recovery?.confirmedReplacementRequestId || latestRun?.reviewed_at),
      });
      this.localStopped = latestRun?.status === 'running';
      if (data.agentMode) this.agentMode = data.agentMode;
      if (data.workspaceId) this.selectedWorkspaceId = data.workspaceId;
      this.renderAgentMode();
      this.renderWorkspaceSelection();
      this.renderThread();
      this.fadeThreadIn();
      this.renderConnectorStatus();
      this.localSequence = Number(data.connectorSequence || 0);
      const connector = this.connectorById(this.connectorId);
      if (connector?.online) {
        // Keep a session-level stream open even without a CR-owned run so a
        // TUI run on the same session appears here in real time.
        const runningRequestId = latestRun?.status === 'running' ? latestRun.request_id : null;
        if (runningRequestId) this.setStreaming(true);
        this.connectLocalEvents(this.localThreadId, runningRequestId || null).catch(() => {});
        // Pending questions/approvals also exist for TUI-origin runs, which
        // have no CR ledger row. Always reconcile from the connector instead
        // of only when `latestRun` is a running CR request.
        await this.refreshLocalPending();
      }
      this.loadHistory();
      } finally {
        if (version === this.localContextVersion) {
          this.setLoading(false);
          if (!this.localSession) this.syncRightPanel();
        }
      }
    },

    async startNew() {
      await this.fadeThreadOut();
      this.stopLocalEvents();
      this.activeId = null;
      this.messages = [];
      this.pendingApproval = null;
      this.draftAttachments = [];
      this.threadAttachments = [];
      this.localContextVersion++;
      this.localThreadId = null;
      this.localSession = null;
      this._pendingRefresh = null;
      this.localRequestId = null;
      this.localAssistant = '';
      this.localReasoning = '';
      this.localApprovals = [];
      this.localInputs = [];
      this.localRecap = null;
      this.localPlan = null;
      this.recapOverride = null;
      this.pendingUserEchoes = [];
      this.clearLocalRecovery();
      this.confirmedBypassFor = null;
      const defaults = await this.loadNewSessionDefaults();
      if (defaults && (defaults.new_session_mode || defaults.new_session_permission_mode || defaults.new_session_model)) {
        this.applyNewSessionDefaultsToComposer(defaults);
      } else {
        this.syncLocalPermission('auto');
      }
      this.localStopped = false;
      this.localSequence = 0;
      this.renderConnectorStatus();
      this.renderAttachments();
      this.setStreaming(false);
      this.syncComposerState();
      this._resetThreadWindow();
      this.renderThread();
      this.loadHistory();
    },

    async loadNewSessionDefaults() {
      try {
        const response = await fetch('/api/tui/preferences', { credentials: 'same-origin' });
        if (!response.ok) return null;
        this._newSessionDefaults = await response.json();
        return this._newSessionDefaults;
      } catch (_) {
        return this._newSessionDefaults || null;
      }
    },

    _hasUserSelectedAgentMode() {
      try {
        return ['code', 'work', 'agent', 'group'].includes(localStorage.getItem('baAgentMode'));
      } catch (_) {
        return false;
      }
    },

    applyNewSessionDefaultsToComposer(prefs = this._newSessionDefaults) {
      const p = prefs || {};
      const mode = String(p.new_session_mode || '').trim();
      // The configured default mode only seeds a composer the user has never
      // chosen a mode for; starting a new conversation must not switch the
      // mode the user is currently using.
      if (['code', 'work', 'agent'].includes(mode) && !this._hasUserSelectedAgentMode()) {
        this.agentMode = mode;
        this.renderAgentMode();
      }
      this.confirmedBypassFor = null;
      this.syncLocalPermission(p.new_session_permission_mode || 'auto');
      const provider = String(p.new_session_provider || '').trim();
      const modelName = String(p.new_session_model || '').trim();
      if (!modelName) {
        this._syncModelSelectFallback();
        return;
      }
      const combined = provider ? `${provider}::${modelName}` : modelName;
      const models = Array.isArray(this.models) ? this.models : [];
      const target = models.find(m => m && (
        m.id === combined
        || (provider && m.provider_id === provider && m.model_id === modelName)
        || (!provider && m.model_id === modelName)
      ));
      if (target) {
        this.setModel(target.id);
      } else {
        // Keep the configured default visible even before a model list is
        // available so the first message uses the selected model.
        this.setModel(combined);
      }
    },

    _syncModelSelectFallback() {
      if (!this.selectedModel()) {
        const first = this.modelsForMode()[0];
        if (first) this.setModel(first.id);
      }
    },

    _resetThreadWindow() {
      const thread = document.getElementById('baThread');
      if (thread) thread._baThreadWindow = null;
      this._invalidateMessageRenderCache();
      this._watchExpandedRows?.clear?.();
      this._watchTailAnchor = null;
    },

    _rowsForThreadWindow(thread, blocks) {
      const state = thread?._baThreadWindow;
      if (!state || state.blocks !== blocks || !state.cache) return null;
      const cache = state.cache;
      const rowBudget = Math.max(24, Number(state.limitRows) || 24);
      const nodeBudget = Math.max(40, (Number(state.limitNodes) || WATCH_THREAD_DOM_BUDGET) - 2);
      const rowAt = (index) => {
        const block = blocks[index];
        const version = Number(block?._version) || 0;
        const key = this.blockKey(block);
        const cached = cache.blockRows.get(index);
        if (cached && cached.version === version && cached.key === key) return cached;
        const rows = this.messageRowsForBlock(block);
        const nodes = rows.reduce((sum, row) => sum + watchNodeCount(row[1]), 0);
        const next = { rows, nodes, count: cache.counts[index], version, key };
        cache.blockRows.set(index, next);
        return next;
      };
      const range = (from, to) => {
        const rows = [];
        let visible = 0;
        let nodes = 0;
        for (let i = from; i < to; i += 1) {
          const block = rowAt(i);
          rows.push(...block.rows);
          visible += block.count;
          nodes += block.nodes;
        }
        return { start: from, end: to, rows, visible, nodes };
      };
      const tail = (end) => {
        let start = end;
        let visible = 0;
        let nodes = 0;
        while (start > 0) {
          const block = rowAt(start - 1);
          if (start < end && (visible + block.count > rowBudget || nodes + block.nodes > nodeBudget)) break;
          start -= 1;
          visible += block.count;
          nodes += block.nodes;
          if (visible >= rowBudget || nodes >= nodeBudget) break;
        }
        return range(start, end);
      };
      let next;
      const previousFollow = followStateFor(thread).follow;
      if (state.forceTail) {
        next = tail(blocks.length);
        state.forceTail = false;
      } else if (previousFollow || state.start == null) {
        next = tail(blocks.length);
      } else {
        const start = state.startKey != null && cache.blockIndex.has(state.startKey)
          ? cache.blockIndex.get(state.startKey)
          : Math.max(0, Math.min(Number(state.start) || 0, blocks.length));
        const end = state.end != null
          ? Math.max(start, Math.min(Number(state.end) || 0, blocks.length))
          : blocks.length;
        next = end < blocks.length ? range(start, end) : tail(blocks.length);
      }
      if (!next.rows.length) next = tail(blocks.length);
      state.start = next.start;
      state.end = next.end;
      state.windowRows = next.visible;
      state.windowNodes = next.nodes;
      state.startKey = blocks[state.start] ? this.blockKey(blocks[state.start]) : null;
      state.endKey = blocks[state.end] ? this.blockKey(blocks[state.end]) : null;
      let hiddenOlder = 0;
      for (let i = 0; i < next.start; i += 1) hiddenOlder += cache.counts[i];
      let hiddenNewer = 0;
      for (let i = next.end; i < cache.counts.length; i += 1) hiddenNewer += cache.counts[i];
      return {
        start: state.start,
        end: state.end,
        excludedRows: cache.totalRows - state.windowRows,
        hiddenOlder,
        hiddenNewer,
        windowRows: state.windowRows,
        windowNodes: state.windowNodes,
        rows: next.rows,
        previousFollow,
        hasOlder: hiddenOlder > 0,
        hasNewer: hiddenNewer > 0,
      };
    },

    fadeThreadIn() {
      const thread = document.getElementById('baThread');
      if (!thread || !motion()) return;
      thread.classList.remove('ba-thread--enter');
      void thread.offsetWidth;
      thread.classList.add('ba-thread--enter');
    },

    fadeThreadOut() {
      const thread = document.getElementById('baThread');
      if (!thread || !thread.children.length) return Promise.resolve();
      thread.classList.remove('cr-fade-in', 'ba-thread--enter');
      thread.classList.add('cr-fade-out');
      return new Promise(resolve => setTimeout(() => {
        thread.replaceChildren();
        thread.classList.remove('cr-fade-out');
        resolve();
      }, 120));
    },

    setFadeText(element, text) {
      if (!element || element.textContent === text) return;
      if (element._crFadeTimer) clearTimeout(element._crFadeTimer);
      element.classList.remove('cr-fade-in');
      element.classList.add('cr-fade-out');
      element._crFadeTimer = setTimeout(() => {
        element._crFadeTimer = null;
        element.textContent = text;
        element.classList.remove('cr-fade-out');
        element.classList.add('cr-fade-in');
      }, 110);
    },

    fadeInElement(element) {
      if (!element || !element.classList) return;
      element.classList.remove('cr-fade-in');
      void element.offsetWidth;
      element.classList.add('cr-fade-in');
    },

    async fadeRemove(element) {
      if (!element) return;
      element.classList.add('cr-fade-out');
      await new Promise(resolve => setTimeout(resolve, 120));
      element.remove();
    },

    renderLocalPlan() {
      const host = document.getElementById('baPlan');
      if (!host) return;
      const plan = this.mode === 'chat' && this.runLocation === 'local' && this.localThreadId ? this.localPlan : null;
      const steps = Array.isArray(plan?.steps)
        ? plan.steps.filter(step => step && typeof step === 'object')
        : [];
      if (!steps.length) {
        this._planSignature = '';
        if (!host.hidden) {
          host.hidden = true;
          host.replaceChildren();
        }
        return;
      }
      const allowed = new Set(['pending', 'in_progress', 'done']);
      const marks = { pending: '○', in_progress: '◐', done: '✓' };
      const signature = JSON.stringify({ steps, note: plan.note || null });
      if (signature === this._planSignature) {
        host.hidden = false;
        return;
      }
      this._planSignature = signature;
      const done = steps.filter(step => step.status === 'done').length;
      const currentStep = steps.find(step => step.status === 'in_progress')
        || steps.find(step => step.status === 'pending')
        || steps[steps.length - 1];
      const collapsedLabel = currentStep?.title
        ? `${t('正在推进任务')} ${done}/${steps.length} : ${currentStep.title}`
        : `${t('正在推进任务')} ${done}/${steps.length}`;
      const collapsed = this._planCollapsed === true;
      host.hidden = false;
      host.dataset.collapsed = String(collapsed);
      setHTML(host, `<div class="ba-plan__details">`
        + `<button type="button" class="ba-plan__head" aria-expanded="${String(!collapsed)}">`
        + `<span data-fluent-icon="clipboard-task-list-ltr-20-regular" data-fluent-size="16" aria-hidden="true"></span>`
        + `<strong class="ba-plan__title-expanded">${t('任务清单')}</strong>`
        + `<strong class="ba-plan__title-collapsed">${Dom.escapeHtml(collapsedLabel)}</strong>`
        + `<span class="ba-plan__progress">${done} / ${steps.length}</span>`
        + `<span class="ba-plan__chevron" data-fluent-icon="chevron-down-16-regular" data-fluent-size="16" aria-hidden="true"></span>`
        + `</button>`
        + `<div class="ba-plan__collapse"><div class="ba-plan__body"><ol class="ba-plan__steps">${steps.map(step => {
          const status = allowed.has(step.status) ? step.status : 'pending';
          return `<li class="ba-plan__step" data-status="${status}"><span class="ba-plan__mark" aria-hidden="true">${marks[status]}</span><span class="ba-plan__title">${Dom.escapeHtml(String(step.title || ''))}</span></li>`;
        }).join('')}</ol>`
        + (plan.note ? `<p class="ba-plan__note">${Dom.escapeHtml(String(plan.note))}</p>` : '')
        + `</div></div></div>`);
      const headBtn = host.querySelector('.ba-plan__head');
      headBtn?.addEventListener('click', () => {
        this._planCollapsed = !this._planCollapsed;
        host.dataset.collapsed = String(this._planCollapsed);
        headBtn.setAttribute('aria-expanded', String(!this._planCollapsed));
      });
    },

    syncUserAvatar() {
      const root = document.getElementById('bloraAgentPage');
      if (!root) return;
      const user = window.app?.user || {};
      const avatar = typeof user.avatar === 'string' ? user.avatar.trim() : '';
      const safeUrl = /^(https?:\/\/|\/)[^\s"'()<>]+$/.test(avatar) ? avatar : '';
      const initial = Array.from(String(user.username || user.display_name || user.email || '我').trim())[0] || '我';
      const key = `${safeUrl}\n${initial}`;
      if (root._baAvatarKey === key) return;
      root._baAvatarKey = key;
      if (safeUrl) {
        root.style.setProperty('--ba-user-avatar', `url("${safeUrl.replace(/"/g, '%22')}") center / cover no-repeat, linear-gradient(150deg, #4ea8ff, #0a84ff)`);
        root.style.setProperty('--ba-user-initial', '""');
      } else {
        root.style.removeProperty('--ba-user-avatar');
        root.style.setProperty('--ba-user-initial', `"${initial.replace(/["\\]/g, '')}"`);
      }
    },

    renderThread(force = false, options = {}) {
      if (document.hidden || (watchLayout && !watchPageActive())) {
        this._watchRenderDirty = true;
        if (this._renderQueued) {
          this._renderQueued = false;
          clearTimeout(this._renderTimer);
          this._renderTimer = null;
        }
        return;
      }
      this._watchRenderDirty = false;
      this.syncUserAvatar();
      if (!force && this.streaming) {
        if (this._renderQueued) return;
        this._renderQueued = true;
        const delay = watchLayout ? 160 : 40;
        this._renderTimer = setTimeout(() => { this._renderQueued = false; this._renderTimer = null; this.renderThread(true); }, delay);
        return;
      }
      if (this._renderQueued) { this._renderQueued = false; clearTimeout(this._renderTimer); this._renderTimer = null; }
      this.renderLocalPlan();
      const thread = document.getElementById('baThread');
      if (!thread) return;
      thread.classList.toggle('ba-thread--watch', watchLayout);
      if (!this.messages.length && !this.localApprovals.length && !this.localInputs.length && !this.localInterrupted && !this.localRecap) {
        const title = this.mode === 'imagine' ? 'Imagine' : (this.mode === 'manage' ? 'Manage' : 'Chat');
        const description = this.mode === 'imagine'
          ? t('选择图像模型，描述想要的画面。')
          : (this.mode === 'manage' ? t('用对话管理实例。写入操作需要你点允许。') : (this.runLocation === 'local' ? t('选择本机连接器，开始新的 Blora 会话。') : t('选择模型，开始对话。')));
        setHTML(thread, `<blora-empty title="${title}" description="${Dom.escapeHtml(description)}"></blora-empty>`);
        return;
      }
      const messages = this.displayMessages();
      const blocks = this.messageBlocks(messages);
      // Keep long desktop transcripts bounded to a visible row/node window
      // just like watch layout, so streaming only reconciles the tail instead
      // of rebuilding every historical message on each event.
      const windowState = this._rowsForThreadWindow(thread, blocks) || this._threadWindow(thread, blocks);
      const rows = windowState ? windowState.rows : this.messageRowsFromBlocks(blocks);
      if (windowState?.hasOlder) {
        rows.unshift(['thread:load-more', `<button type="button" class="ba-thread-history" data-thread-load-more>${t('加载更早的消息')}</button>`]);
      }
      if (windowState?.hasNewer) {
        rows.push(['thread:load-newer', `<button type="button" class="ba-thread-history" data-thread-load-newer>${t('最新')}</button>`]);
      }
      let html = this.localPendingHtml();
      if (this.pendingApproval && !messages.some(message => message.tool_call_id === this.pendingApproval.id)) {
        html += this.toolCard(this.pendingApproval.name, JSON.stringify(this.pendingApproval.arguments || {}, null, 2), true, this.pendingApproval.preview);
      }
      if (html) {
        for (const card of Dom.parseHTML(html).children) {
          const id = card.dataset.inputCard ? `input:${card.dataset.inputCard}`
            : card.dataset.approvalCard ? `approval:${card.dataset.approvalCard}`
              : card.hasAttribute('data-recap-card') ? 'recap' : `other:${rows.length}`;
          const source = this.localInputs.find(input => input.inputRequestId === card.dataset.inputCard);
          rows.push([`card:${id}`, card.outerHTML, source && JSON.stringify(source)]);
        }
      }
      const anchor = options.preserveScroll ? (() => {
        const scroller = followStateFor(thread).scroller;
        const state = followStateFor(thread);
        state.follow = false;
        thread.style.overflowAnchor = 'none';
        const row = options.preserveRow ? thread.querySelector(`[data-watch-row="${CSS.escape(options.preserveRow)}"]`) : null;
        return {
          scroller,
          state,
          height: scroller.scrollHeight,
          top: scroller.scrollTop,
          row,
          rowTop: row ? row.getBoundingClientRect().top : 0,
        };
      })() : null;
      updateThread(thread, rows, this.streaming || messages.some(message => message._new));
      this.mountUiHosts(thread);
      if (thread._baThreadWindow && windowState) {
        if (rows.length !== windowState.windowRows) thread._baThreadWindow.windowRows = rows.length;
        thread._baThreadWindow.windowNodes = windowState.windowNodes;
      }
      if (anchor) {
        const nextRow = options.preserveRow ? thread.querySelector(`[data-watch-row="${CSS.escape(options.preserveRow)}"]`) : null;
        const delta = anchor.height ? anchor.scroller.scrollHeight - anchor.height : 0;
        const top = anchor.row && nextRow
          ? anchor.scroller.scrollTop + (nextRow.getBoundingClientRect().top - anchor.rowTop)
          : anchor.top + Math.max(0, delta);
        anchor.state.programmatic = true;
        anchor.scroller.scrollTop = top;
        requestAnimationFrame(() => {
          anchor.state.programmatic = false;
          thread.style.removeProperty('overflow-anchor');
        });
      }
      const recapStar = thread.querySelector('[data-recap-star]');
      if (recapStar && !recapStar._loaderRaf) this.mountBloraLoader(recapStar, true);
      if (this.streaming) this.updateWorkStatus();
      for (const message of messages) if (message._new) {
        delete message._new;
        if (message._cacheOwner?._new) delete message._cacheOwner._new;
      }
      if (this._messageRenderCache?.messages === messages) {
        this._messageRenderCache.tail = this._messageTailSnapshot(this._messageRenderCache.source);
      }
      this._newApprovals.clear();
      this._newInputs.clear();
    },

    _threadWindow(thread, blocks) {
      if (!thread._baThreadWindow || thread._baThreadWindow.messages !== this.messages) {
        thread._baThreadWindow = {
          messages: this.messages,
          start: null,
          end: null,
          startKey: null,
          endKey: null,
          limitRows: watchLayout ? 24 : 80,
          limitNodes: watchLayout ? WATCH_THREAD_DOM_BUDGET : 1800,
          windowRows: 0,
          windowNodes: 0,
          forceTail: false,
          loadOlder: false,
        };
      }
      const state = thread._baThreadWindow;
      state.blocks = blocks;
      const previousFollow = followStateFor(thread).follow;
      let cache = state.cache?.blocks === blocks ? state.cache : null;
      if (!cache) {
        const counts = new Array(blocks.length);
        const blockIndex = new Map();
        let totalRows = 0;
        for (let i = 0; i < blocks.length; i += 1) {
          const count = this.blockRowCount(blocks[i]);
          counts[i] = count;
          totalRows += count;
          const key = this.blockKey(blocks[i]);
          if (!blockIndex.has(key)) blockIndex.set(key, i);
        }
        cache = { blocks, counts, blockIndex, blockRows: new Map(), totalRows };
      }
      const { counts, blockIndex, totalRows } = cache;
      const rowBudget = Math.max(24, Number(state.limitRows) || 24);
      const nodeBudget = Math.max(40, (Number(state.limitNodes) || WATCH_THREAD_DOM_BUDGET) - 2);
      const blockRowsCache = cache.blockRows;
      const blockRows = (index) => {
        const block = blocks[index];
        const version = Number(block?._version) || 0;
        const cached = blockRowsCache.get(index);
        const key = this.blockKey(block);
        if (!cached || cached.version !== version || cached.key !== key) {
          const rows = this.messageRowsForBlock(blocks[index]);
          const nodes = rows.reduce((sum, row) => sum + watchNodeCount(row[1]), 0);
          const next = { rows, nodes, count: counts[index], version, key };
          blockRowsCache.set(index, next);
          return next;
        }
        return cached;
      };
      const buildRange = (from, to) => {
        const rows = [];
        let visible = 0;
        let nodes = 0;
        for (let i = from; i < to; i += 1) {
          const block = blockRows(i);
          rows.push(...block.rows);
          visible += block.count;
          nodes += block.nodes;
        }
        return { start: from, end: to, rows, visible, nodes };
      };
      const tailRange = (end) => {
        let start = end;
        let visible = 0;
        let nodes = 0;
        while (start > 0) {
          const block = blockRows(start - 1);
          if (start < end && (visible + block.count > rowBudget || nodes + block.nodes > nodeBudget)) break;
          start -= 1;
          visible += block.count;
          nodes += block.nodes;
          if (visible >= rowBudget || nodes >= nodeBudget) break;
        }
        return buildRange(start, end);
      };
      const extendOlder = (from, to) => {
        if (from <= 0) return buildRange(from, to);
        let start = from;
        let visible = 0;
        let nodes = 0;
        for (let i = from; i < to; i += 1) {
          const block = blockRows(i);
          visible += block.count;
          nodes += block.nodes;
        }
        while (start > 0) {
          const block = blockRows(start - 1);
          if (visible + block.count > rowBudget || nodes + block.nodes > nodeBudget) break;
          start -= 1;
          visible += block.count;
          nodes += block.nodes;
        }
        if (start < from) return buildRange(start, to);
        // The current page already fills the node budget. Keep a short suffix
        // from the top of the current page so the first visible row can stay
        // anchored while an older page is inserted above it.
        const keepRowCap = Math.max(1, Math.min(8, Math.floor(rowBudget / 3)));
        const keepNodeCap = Math.max(12, Math.min(28, Math.floor(nodeBudget / 3)));
        let keepEnd = from;
        let keepRows = 0;
        let keepNodes = 0;
        while (keepEnd < to) {
          const block = blockRows(keepEnd);
          if (keepEnd > from && (keepRows + block.count > keepRowCap || keepNodes + block.nodes > keepNodeCap)) break;
          keepEnd += 1;
          keepRows += block.count;
          keepNodes += block.nodes;
          if (keepRows >= keepRowCap || keepNodes >= keepNodeCap) break;
        }
        const olderRowBudget = Math.max(0, rowBudget - keepRows);
        const olderNodeBudget = Math.max(0, nodeBudget - keepNodes);
        let startWithTail = from;
        let pageRows = 0;
        let pageNodes = 0;
        while (startWithTail > 0) {
          const block = blockRows(startWithTail - 1);
          if (pageRows + block.count > olderRowBudget || pageNodes + block.nodes > olderNodeBudget) break;
          startWithTail -= 1;
          pageRows += block.count;
          pageNodes += block.nodes;
          if (pageRows >= olderRowBudget || pageNodes >= olderNodeBudget) break;
        }
        if (startWithTail < from) return buildRange(startWithTail, keepEnd);
        // A single block larger than the whole budget still needs a usable
        // older window, even though it cannot share space with the anchor.
        let end = from;
        pageRows = 0;
        pageNodes = 0;
        while (end > 0) {
          const block = blockRows(end - 1);
          if (end < from && (pageRows + block.count > rowBudget || pageNodes + block.nodes > nodeBudget)) break;
          end -= 1;
          pageRows += block.count;
          pageNodes += block.nodes;
          if (pageRows >= rowBudget || pageNodes >= nodeBudget) break;
        }
        return buildRange(end, from);
      };
      let window;
      if (state.forceTail) {
        window = tailRange(blocks.length);
        state.forceTail = false;
      } else if (previousFollow && !state.loadOlder) {
        window = tailRange(blocks.length);
      } else if (state.start == null) {
        window = tailRange(blocks.length);
      } else if (state.loadOlder && state.start > 0) {
        window = extendOlder(state.start, state.end ?? blocks.length);
        state.loadOlder = false;
      } else {
        state.loadOlder = false;
        const startIndex = state.startKey != null && blockIndex.has(state.startKey)
          ? blockIndex.get(state.startKey)
          : Math.max(0, Math.min(state.start, blocks.length));
        const endIndex = state.end != null
          ? Math.max(startIndex, Math.min(state.end, blocks.length))
          : blocks.length;
        if (endIndex < blocks.length) {
          window = buildRange(startIndex, endIndex);
        } else {
          window = tailRange(blocks.length);
        }
      }
      if (!window.rows.length) window = tailRange(blocks.length);
      state.cache = cache;
      state.start = window.start;
      state.end = window.end;
      state.windowRows = window.visible;
      state.windowNodes = window.nodes;
      state.startKey = blocks[state.start] ? this.blockKey(blocks[state.start]) : null;
      state.endKey = blocks[state.end] ? this.blockKey(blocks[state.end]) : null;
      let hiddenOlder = 0;
      for (let i = 0; i < window.start; i += 1) hiddenOlder += counts[i];
      let hiddenNewer = 0;
      for (let i = window.end; i < counts.length; i += 1) hiddenNewer += counts[i];
      return {
        start: state.start,
        end: state.end,
        excludedRows: totalRows - state.windowRows,
        hiddenOlder,
        hiddenNewer,
        windowRows: state.windowRows,
        windowNodes: state.windowNodes,
        rows: window.rows,
        previousFollow,
        hasOlder: hiddenOlder > 0,
        hasNewer: hiddenNewer > 0,
      };
    },

    _loadMoreThreadHistory(thread) {
      const state = thread?._baThreadWindow;
      if (!state || state.start === null || state.start <= 0) return;
      state.limitRows = Math.max(24, (Number(state.limitRows) || 24) + 24);
      state.loadOlder = true;
      state.forceTail = false;
      state.cache = null;
      this.renderThread(true, {
        preserveScroll: true,
        preserveRow: state.startKey || null,
      });
    },

    _loadLatestThreadHistory(thread) {
      const state = thread?._baThreadWindow;
      if (!state) return;
      state.startKey = null;
      state.endKey = null;
      state.start = null;
      state.end = null;
      state.limitRows = watchLayout ? 24 : 80;
      state.limitNodes = watchLayout ? WATCH_THREAD_DOM_BUDGET : 1800;
      state.forceTail = true;
      state.loadOlder = false;
      const follow = thread ? followStateFor(thread) : null;
      if (follow) follow.follow = true;
      this.renderThread(true);
    },

    _invalidateMessageRenderCache() {
      this._messageRenderCache = null;
    },

    _rebuildDisplayMessages() {
      // Older transcripts can hold an assistant row created by the first text
      // delta before the thinking that preceded it. Merge split reasoning rows
      // and put that thinking back in front of the answer it belongs to.
      const source = Array.isArray(this.messages) ? this.messages : [];
      const messages = [];
      const entryBySource = new WeakMap();
      const rowIds = this._messageRowIds || (this._messageRowIds = new WeakMap());
      let assistantTexts = new Set();
      for (let i = 0; i < source.length; i += 1) {
        const item = source[i];
        const normalized = normalizeMessage(item, i);
        if (!normalized) continue;
        if (normalized.role === 'reasoning' && messages[messages.length - 1]?.role === 'reasoning') {
          const previous = messages[messages.length - 1];
          previous.content = `${previous.content || ''}${previous.content ? '\n' : ''}${normalized.content || ''}`;
          previous._endSourceIndex = i;
          const left = Number(previous.connector_sequence);
          const right = Number(normalized.connector_sequence);
          if (Number.isFinite(right) && (!Number.isFinite(left) || right < left)) previous.connector_sequence = right;
          continue;
        }
        if (normalized.role === 'assistant' && !normalized.tool_calls
          && !normalized.content.trim() && !normalized.reasoning.trim()) continue;
        if (normalized.role === 'user') assistantTexts.clear();
        if (normalized.role === 'assistant' && !normalized.tool_calls && normalized.content.trim() !== '') {
          const norm = normalized.content.trim();
          if (assistantTexts.has(norm)) continue;
          assistantTexts.add(norm);
        }
        let rowId = rowIds.get(item);
        if (!rowId) {
          rowId = (this._messageRowId || 0) + 1;
          this._messageRowId = rowId;
          rowIds.set(item, rowId);
        }
        normalized._rowId = rowId;
        messages.push(normalized);
        entryBySource.set(item, normalized);
      }
      for (let index = 0; index < messages.length - 1; index += 1) {
        const answer = messages[index];
        const thinking = messages[index + 1];
        const answerSeq = Number(answer.connector_sequence);
        const thinkingSeq = Number(thinking.connector_sequence);
        if (answer.role === 'assistant' && thinking.role === 'reasoning'
          && Number.isFinite(answerSeq) && Number.isFinite(thinkingSeq)
          && thinkingSeq < answerSeq) {
          messages[index] = thinking;
          messages[index + 1] = answer;
          index += 1;
        }
      }
      this._messageRenderCache = {
        source,
        sourceLength: source.length,
        tail: this._messageTailSnapshot(source),
        messages,
        entryBySource,
        blocks: null,
        blocksValid: false,
        blockByMessage: null,
      };
      return messages;
    },

    _messageTailSnapshot(source) {
      const values = [];
      const start = Math.max(0, source.length - 8);
      for (let i = start; i < source.length; i += 1) {
        const item = source[i];
        if (!item || typeof item !== 'object') {
          values.push({ item, valid: false });
          continue;
        }
        const meta = item.tool_calls && typeof item.tool_calls === 'object' ? item.tool_calls : null;
        values.push({
          item,
          valid: true,
          role: item.role,
          content: item.content,
          reasoning: item.reasoning,
          toolName: item.tool_name,
          toolCallId: item.tool_call_id,
          sequence: item.connector_sequence,
          queued: Boolean(item._queued),
          fresh: Boolean(item._new),
          shareOffer: Boolean(item._shareOffer),
          shareAnswered: Boolean(item._shareAnswered),
          shareDismissed: Boolean(item._shareDismissed),
          attachments: item.attachments,
          meta,
          status: meta?.status,
          error: meta?.error,
          metaName: meta?.name,
          metaArguments: meta?.arguments,
        });
      }
      return values;
    },

    _tailSnapshotMatches(previous, source) {
      if (!previous || previous.length !== Math.min(8, source.length)) return false;
      for (let offset = 0; offset < previous.length; offset += 1) {
        const saved = previous[offset];
        const index = Math.max(0, source.length - 8) + offset;
        const item = source[index];
        if (saved.item !== item) return false;
        if (!saved.valid) {
          if (item && typeof item === 'object') return false;
          continue;
        }
        if (!item || typeof item !== 'object' || item.role !== saved.role
          || item.content !== saved.content || item.reasoning !== saved.reasoning
          || item.tool_name !== saved.toolName || item.tool_call_id !== saved.toolCallId
          || item.connector_sequence !== saved.sequence
          || Boolean(item._queued) !== saved.queued || Boolean(item._new) !== saved.fresh
          || Boolean(item._shareOffer) !== saved.shareOffer
          || Boolean(item._shareAnswered) !== saved.shareAnswered
          || Boolean(item._shareDismissed) !== saved.shareDismissed
          || item.attachments !== saved.attachments) return false;
        const meta = item.tool_calls && typeof item.tool_calls === 'object' ? item.tool_calls : null;
        if ((meta === null) !== (saved.meta === null)) return false;
        if (meta && (meta !== saved.meta || meta.status !== saved.status
          || meta.error !== saved.error || meta.name !== saved.metaName
          || meta.arguments !== saved.metaArguments)) return false;
      }
      return true;
    },

    displayMessages() {
      const source = Array.isArray(this.messages) ? this.messages : [];
      const cache = this._messageRenderCache;
      if (!cache || cache.source !== source || cache.sourceLength !== source.length) {
        return this._rebuildDisplayMessages();
      }
      if (this._tailSnapshotMatches(cache.tail, source)) return cache.messages;
      // Streaming updates usually mutate only the last few source rows. Refresh
      // those wrappers in place so 5,000-message transcripts avoid a full copy
      // and regroup on every delta.
      const start = Math.max(0, source.length - 8);
      let structuralChange = false;
      const updatedMessages = new Set();
      for (let i = start; i < source.length; i += 1) {
        const item = source[i];
        if (!item || typeof item !== 'object') {
          structuralChange = true;
          break;
        }
        const entry = cache.entryBySource.get(item);
        if (!entry) {
          structuralChange = true;
          break;
        }
        if (entry.role !== item.role) {
          structuralChange = true;
          break;
        }
        const meta = item.tool_calls && typeof item.tool_calls === 'object' ? item.tool_calls : null;
        const savedMeta = entry._cacheToolCalls;
        if ((meta === null) !== (savedMeta === null)) {
          structuralChange = true;
          break;
        }
        const nextContent = messageText(item.content);
        const nextReasoning = messageText(item.reasoning);
        if (entry.content.trim() === '' && nextContent.trim() !== ''
          && item.role === 'assistant' && !item.tool_calls) {
          structuralChange = true;
          break;
        }
        entry.content = nextContent;
        entry.reasoning = nextReasoning;
        entry._queued = item._queued;
        entry._new = item._new;
        entry._shareOffer = item._shareOffer;
        entry._shareAnswered = item._shareAnswered;
        entry._shareDismissed = item._shareDismissed;
        entry.attachments = item.attachments;
        entry.tool_name = item.tool_name;
        entry.tool_call_id = item.tool_call_id;
        entry.connector_sequence = item.connector_sequence;
        entry._cacheToolCalls = meta ? {
          ref: meta,
          status: meta.status,
          error: meta.error,
          name: meta.name,
          arguments: meta.arguments,
        } : null;
        updatedMessages.add(entry);
      }
      if (structuralChange) return this._rebuildDisplayMessages();
      cache.tail = this._messageTailSnapshot(source);
      cache.blocksValid = true;
      if (cache.blocks && cache.blockByMessage) {
        const touched = new Set();
        for (const message of updatedMessages) {
          const block = cache.blockByMessage.get(message);
          if (block) touched.add(block);
        }
        for (const block of touched) {
          block._version = (block._version || 0) + 1;
          if (block.type !== 'activity') continue;
          const tools = block.items.filter(item => item.role === 'tool');
          const thoughts = block.items.filter(item => item.role === 'reasoning');
          block._tools = tools;
          block._thoughts = thoughts;
          block._rowCount = tools.length >= 3 || (!tools.length && thoughts.length >= 2)
            ? 1
            : block.items.length;
        }
      }
      return cache.messages;
    },

    messagesHtml() {
      return this.messageRows().map(([, html]) => html).join('');
    },

    messageRows() {
      return this.messageRowsFromBlocks(this.messageBlocks());
    },

    messageBlocks(messages = this.displayMessages()) {
      const cache = this._messageRenderCache;
      if (messages === cache?.messages && cache.blocksValid && cache.blocks) return cache.blocks;
      // 与本机会话时间线一致：连续工具/思考折叠为摘要行，用户/助手消息作为分段边界。
      const blocks = [];
      for (const message of messages) {
        const isActivity = message.role === 'reasoning'
          || (message.role === 'tool' && message.tool_calls && typeof message.tool_calls === 'object' && message.tool_calls.status);
        if (!isActivity) {
          blocks.push({ type: 'message', message });
          continue;
        }
        const last = blocks[blocks.length - 1];
        if (last && last.type === 'activity') last.items.push(message);
        else blocks.push({ type: 'activity', items: [message] });
      }
      for (const block of blocks) {
        block._version = 0;
        if (block.type === 'message') {
          block._rowCount = 1;
          block._key = `${block.message._rowId}:${block.message.role}`;
          continue;
        }
        const tools = block.items.filter(item => item.role === 'tool');
        const thoughts = block.items.filter(item => item.role === 'reasoning');
        block._tools = tools;
        block._thoughts = thoughts;
        block._rowCount = tools.length >= 3 || (!tools.length && thoughts.length >= 2)
          ? 1
          : block.items.length;
        if (tools.length >= 3) block._key = `${block.items[0]._rowId}:group`;
        else if (!tools.length && thoughts.length >= 2) block._key = `${block.items[0]._rowId}:thoughts`;
        else block._key = block.items.map(item => `${item._rowId}:${item.role}`).join('|');
      }
      if (messages === cache?.messages) {
        cache.blocks = blocks;
        cache.blocksValid = true;
        cache.blockByMessage = new Map();
        for (const block of blocks) {
          if (block.type === 'message') cache.blockByMessage.set(block.message, block);
          else for (const item of block.items) cache.blockByMessage.set(item, block);
        }
      }
      return blocks;
    },

    blockRowCount(block) {
      if (Number.isInteger(block._rowCount)) return block._rowCount;
      if (block.type === 'message') return 1;
      const tools = block.items.filter(item => item.role === 'tool');
      const thoughts = block.items.filter(item => item.role === 'reasoning');
      if (tools.length >= 3 || (!tools.length && thoughts.length >= 2)) return 1;
      return block.items.length;
    },

    blockKey(block) {
      if (block._key) return block._key;
      if (block.type === 'message') return `${block.message._rowId}:${block.message.role}`;
      const tools = block.items.filter(item => item.role === 'tool');
      const thoughts = block.items.filter(item => item.role === 'reasoning');
      if (tools.length >= 3) return `${block.items[0]._rowId}:group`;
      if (!tools.length && thoughts.length >= 2) return `${block.items[0]._rowId}:thoughts`;
      return block.items.map(item => `${item._rowId}:${item.role}`).join('|');
    },

    messageRowsForBlock(block) {
      if (block.type === 'message') {
        const key = this.blockKey(block);
        return [[key, this.bubbleHtml(block.message, key), null, block.message, block.message._rowId]];
      }
      const tools = block._tools || (block._tools = block.items.filter(item => item.role === 'tool'));
      const thoughts = block._thoughts || (block._thoughts = block.items.filter(item => item.role === 'reasoning'));
      if (tools.length >= 3) return [[this.blockKey(block), this.toolSummaryHtml(block.items, tools, thoughts)]];
      if (!tools.length && thoughts.length >= 2) return [[this.blockKey(block), this.thinkingSummaryHtml(thoughts)]];
      return block.items.map(item => [
        `${item._rowId}:${item.role}`,
        item.role === 'tool' ? this.localToolCard(item) : this.reasoningHtml(item),
        null,
        null,
        item._rowId,
      ]);
    },

    messageRowsFromBlocks(blocks, start = 0) {
      return blocks.slice(start).flatMap((block) => {
        if (block.type === 'message') return [[this.blockKey(block), this.bubbleHtml(block.message), null, block.message, block.message._rowId]];
        const tools = block._tools || (block._tools = block.items.filter(item => item.role === 'tool'));
        const thoughts = block._thoughts || (block._thoughts = block.items.filter(item => item.role === 'reasoning'));
        if (tools.length >= 3) return [[this.blockKey(block), this.toolSummaryHtml(block.items, tools, thoughts)]];
        if (!tools.length && thoughts.length >= 2) return [[this.blockKey(block), this.thinkingSummaryHtml(thoughts)]];
        return block.items.map(item => [
          `${item._rowId}:${item.role}`,
          item.role === 'tool' ? this.localToolCard(item) : this.reasoningHtml(item),
          null,
          null,
          item._rowId,
        ]);
      });
    },

    toolEvent(message) {
      const meta = message.tool_calls && typeof message.tool_calls === 'object' ? message.tool_calls : {};
      let args = meta.arguments;
      if (typeof args === 'string') {
        try { args = JSON.parse(args); } catch (_) { args = null; }
      }
      return {
        type: 'tool_call',
        name: message.tool_name || 'tool',
        argsObj: args && typeof args === 'object' ? args : null,
        argsPreview: meta.arguments == null
          ? ''
          : (typeof meta.arguments === 'string' ? meta.arguments : JSON.stringify(meta.arguments)),
        resultPreview: String(message.content || ''),
        is_error: meta.status === 'failed',
      };
    },

    toolSummaryHtml(items, tools, thoughts) {
      const counts = {};
      const hashes = [];
      let errors = 0;
      let running = false;
      for (const message of tools) {
        const meta = message.tool_calls && typeof message.tool_calls === 'object' ? message.tool_calls : {};
        if (meta.status === 'failed') errors += 1;
        if (meta.status === 'running') running = true;
        const event = this.toolEvent(message);
        const category = typeof classifyToolEvent === 'function' ? classifyToolEvent(event) : 'other';
        counts[category] = (counts[category] || 0) + 1;
        if (category === 'commit' && typeof extractCommitHashFromText === 'function') {
          const hash = extractCommitHashFromText(event.resultPreview);
          if (hash && !hashes.includes(hash)) hashes.push(hash);
        }
      }
      const sentence = typeof summarySentence === 'function'
        ? summarySentence(counts, hashes, t, thoughts.length)
        : '';
      const label = sentence || Dom.escapeHtml(t('执行了 {count} 次工具调用', { count: tools.length }));
      const errorTag = errors ? `<span class="ba-activity__error">${errors} ${t('项失败')}</span>` : '';
      const open = running || (this.streaming && !this.localAssistant);
      const included = watchLayout ? items.slice(-WATCH_ACTIVITY_ITEM_LIMIT) : items;
      const omitted = items.length - included.length;
      const omittedHtml = omitted > 0
        ? `<div class="ba-activity__omitted">${t('另有 {count} 项已省略', { count: omitted })}</div>`
        : '';
      return `<details class="ba-activity${items.some(item => item._new) ? ' cr-fade-in' : ''}"${open ? ' open' : ''}>
        <summary class="ba-activity__line">
          <span class="ba-activity__dot" aria-hidden="true"></span>
          <span class="ba-activity__text">${label}</span>
          ${errorTag}
          <span class="ba-activity__count">${tools.length} ${t('次操作')}</span>
        </summary>
        <div class="ba-activity__items">${omittedHtml}${included.map(item => (item.role === 'tool' ? this.localToolCard(item) : this.reasoningHtml(item))).join('')}</div>
      </details>`;
    },

    thinkingSummaryHtml(thoughts) {
      const open = !!(this.streaming && !this.localAssistant);
      const included = watchLayout ? thoughts.slice(-WATCH_ACTIVITY_ITEM_LIMIT) : thoughts;
      const omitted = thoughts.length - included.length;
      const omittedHtml = omitted > 0
        ? `<div class="ba-activity__omitted">${t('另有 {count} 项已省略', { count: omitted })}</div>`
        : '';
      return `<details class="ba-activity ba-activity--thinking${thoughts.some(item => item._new) ? ' cr-fade-in' : ''}"${open ? ' open' : ''}>
        <summary class="ba-activity__line">
          <span class="ba-activity__dot ba-activity__dot--thinking" aria-hidden="true"></span>
          <span class="ba-activity__text">${t('已深度思考')}</span>
          <span class="ba-activity__count">${thoughts.length} ${t('段思考')} · ${t('展开全部')}</span>
        </summary>
        <div class="ba-activity__items">${omittedHtml}${included.map(message => this.reasoningHtml(message)).join('')}</div>
      </details>`;
    },

    reasoningHtml(message) {
      const text = String(message.content || '');
      if (!text) return '';
      return `<details class="ba-thinking-detail${message._new ? ' cr-fade-in' : ''}"><summary><span class="ba-activity__dot ba-activity__dot--thinking" aria-hidden="true"></span><span>${t('思考')}</span></summary><pre>${Dom.escapeHtml(text)}</pre></details>`;
    },

    localInputCard(item) {
      const questions = Array.isArray(item.questions) && item.questions.length
        ? item.questions
        : [{
          id: 'legacy',
          kind: (item.options || []).length ? 'single' : 'text',
          question: item.question || '',
          options: (item.options || []).map(label => ({ label, other: false })),
        }];
      const current = this.localQuestionPage(item.inputRequestId, questions.length);
      const body = questions
        .map((question, index) => this.localQuestionHtml(item, question, index, index !== current))
        .join('');
      const pager = questions.length > 1
        ? `<div class="ba-question-nav">`
          + `<button type="button" class="blora-button" data-variant="ghost" data-size="icon" data-question-prev aria-label="${Dom.escapeHtml(t('上一题'))}"${current === 0 ? ' disabled' : ''}><span data-fluent-icon="chevron-left-16-regular" data-fluent-size="16" aria-hidden="true"></span></button>`
          + `<span class="ba-question-nav__count" data-question-page-label>${current + 1} / ${questions.length}</span>`
          + `<button type="button" class="blora-button" data-variant="ghost" data-size="icon" data-question-next aria-label="${Dom.escapeHtml(t('下一题'))}"${current === questions.length - 1 ? ' disabled' : ''}><span data-fluent-icon="chevron-right-16-regular" data-fluent-size="16" aria-hidden="true"></span></button>`
          + `</div>`
        : '';
      return `<article class="ba-card${this._newInputs.has(item.inputRequestId) ? ' cr-fade-in' : ''}" data-input-card="${Dom.escapeHtml(item.inputRequestId)}"><header><span>${t('本机提问')}</span>${pager}</header>${body}<div class="ba-card__actions"><button type="button" class="blora-button" data-variant="primary" data-size="sm" data-local-input="${Dom.escapeHtml(item.inputRequestId)}" data-run-id="${Dom.escapeHtml(item.runId)}">${t('回答')}</button></div></article>`;
    },

    localQuestionPage(inputRequestId, count) {
      const saved = Number(this.questionPages?.[inputRequestId] || 0);
      return Math.max(0, Math.min(Number.isFinite(saved) ? saved : 0, Math.max(0, count - 1)));
    },

    setQuestionPage(inputRequestId, index, focus = false) {
      const card = document.querySelector(`[data-input-card="${CSS.escape(inputRequestId)}"]`);
      if (!card) return;
      const questions = [...card.querySelectorAll('[data-question-index]')];
      if (!questions.length) return;
      const next = Math.max(0, Math.min(Number(index) || 0, questions.length - 1));
      this.questionPages[inputRequestId] = next;
      questions.forEach((question, questionIndex) => {
        question.hidden = questionIndex !== next;
      });
      const label = card.querySelector('[data-question-page-label]');
      if (label) label.textContent = `${next + 1} / ${questions.length}`;
      const previous = card.querySelector('[data-question-prev]');
      const following = card.querySelector('[data-question-next]');
      if (previous) previous.disabled = next === 0;
      if (following) following.disabled = next === questions.length - 1;
      if (focus) questions[next].querySelector('input, textarea')?.focus({ preventScroll: true });
    },

    moveQuestion(inputRequestId, delta) {
      const card = document.querySelector(`[data-input-card="${CSS.escape(inputRequestId)}"]`);
      if (!card) return;
      const count = card.querySelectorAll('[data-question-index]').length;
      this.setQuestionPage(inputRequestId, this.localQuestionPage(inputRequestId, count) + delta);
    },

    localQuestionHtml(item, question, index, hidden = false) {
      const kind = String(question.kind || 'text');
      const prompt = `<p class="ba-question__text"><strong>${index + 1}.</strong> ${question.header ? `<small class="ba-question__header">${Dom.escapeHtml(question.header)}</small>` : ''}${Dom.escapeHtml(question.question || '')}</p>`;
      const wrapper = inner => `<div class="ba-question" data-question-index="${index}" data-kind="${Dom.escapeHtml(kind)}"${hidden ? ' hidden' : ''}>${inner}</div>`;
      if (kind === 'text' || kind === 'folder' || kind === 'file') {
        const placeholder = kind === 'folder'
          ? t('工作区内的文件夹路径')
          : kind === 'file' ? t('工作区内的文件路径') : t('请输入回答');
        return wrapper(`${prompt}<input class="blora-input" data-local-question="${index}" placeholder="${placeholder}">`);
      }
      const options = Array.isArray(question.options) && question.options.length
        ? question.options
        : (kind === 'boolean' ? [{ label: '是' }, { label: '否' }, { label: '其他', other: true }] : []);
      const inputType = kind === 'multi' ? 'checkbox' : 'radio';
      const name = `cr-q-${item.inputRequestId}-${index}`;
      const choices = options.map(option => {
        const choice = option && typeof option === 'object' ? option : { label: String(option ?? '') };
        const label = String(choice.label || '');
        const value = choice.other ? '__other__' : label;
        const description = choice.description
          ? `<small class="ba-question__hint">${Dom.escapeHtml(choice.description)}</small>`
          : '';
        const otherAttr = choice.other ? ` data-local-other-check="${index}"` : '';
        const otherInput = choice.other
          ? `<input class="blora-input" data-local-other="${index}" placeholder="${t('请输入“其他”内容')}">`
          : '';
        return `<label class="ba-choice"><input type="${inputType}" name="${Dom.escapeHtml(name)}" data-local-choice="${index}" data-choice-label="${Dom.escapeHtml(value)}" value="${Dom.escapeHtml(value)}"${otherAttr}> <span>${Dom.escapeHtml(label)}</span>${description}</label>${otherInput}`;
      }).join('');
      return wrapper(`${prompt}<div class="ba-question__choices">${choices}</div>`);
    },

    questionAnswerTitle(question) {
      const header = String(question?.header || '').trim();
      const raw = String(header || question?.question || '').split('\n')[0];
      const title = Array.from(raw.replace(/[：:]/g, '')).slice(0, 80).join('').trim();
      return title || '问题';
    },

    composeLocalInputAnswer(item) {
      const card = document.querySelector(`[data-input-card="${CSS.escape(item.inputRequestId)}"]`);
      if (!card) return { error: t('提问卡片已失效') };
      const questions = Array.isArray(item.questions) && item.questions.length
        ? item.questions
        : [{ kind: 'text', question: item.question || '' }];
      const lines = [];
      for (let index = 0; index < questions.length; index += 1) {
        const question = questions[index];
        const kind = String(question.kind || 'text');
        let value = '';
        if (kind === 'text' || kind === 'folder' || kind === 'file') {
          value = String(card.querySelector(`[data-local-question="${index}"]`)?.value || '').trim();
        } else if (kind === 'multi') {
          const selected = [...card.querySelectorAll(`[data-local-choice="${index}"]:checked`)]
            .map(input => input.dataset.choiceLabel || '')
            .filter(label => label && label !== '__other__');
          if (card.querySelector(`[data-local-other-check="${index}"]:checked`)) {
            const other = String(card.querySelector(`[data-local-other="${index}"]`)?.value || '').trim();
            if (!other) return { error: t('请填写“其他”内容'), index };
            selected.push(other);
          }
          value = selected.join(', ');
        } else {
          const checked = card.querySelector(`[data-local-choice="${index}"]:checked`);
          if (checked?.dataset.choiceLabel === '__other__') {
            value = String(card.querySelector(`[data-local-other="${index}"]`)?.value || '').trim();
            if (!value) return { error: t('请填写“其他”内容'), index };
          } else {
            value = checked?.dataset.choiceLabel || '';
          }
        }
        if (!value) return { error: t('请回答每一道题'), index };
        lines.push(`${index + 1}. ${this.questionAnswerTitle(question)}：${value}`);
      }
      return { answer: lines.join('\n') };
    },

    recapHtml(message) {
      const meta = message.tool_calls || {};
      const labels = { completed: t('复核通过'), incomplete: t('尚未完成，继续执行'), paused: t('已暂停'),
        impossible: t('无法完成'), failed: t('复核失败，任务完成情况未确认') };
      const status = Object.hasOwn(labels, meta.status) ? meta.status : 'failed';
      const sections = [[t('判定依据'), meta.reasons], [t('验证证据'), meta.evidence], [t('待完成'), meta.remaining]]
        .filter(([, values]) => Array.isArray(values) && values.length)
        .map(([name, values]) => `<strong>${name}</strong><ul>${values.map(value => `<li>${Dom.escapeHtml(value)}</li>`).join('')}</ul>`).join('');
      const title = `<strong>${labels[status]}</strong><small>${t('完成度复核')} · ${Number(meta.cycle) || 1}</small>`;
      const summary = message.content ? `<p>${Dom.escapeHtml(message.content)}</p>` : '';
      const needed = meta.neededFromUser ? `<p>${Dom.escapeHtml(meta.neededFromUser)}</p>` : '';
      return `<article class="ba-recap" data-status="${status}">${title}${summary}${needed}${sections ? `<details><summary>${t('复核详情')}</summary>${sections}</details>` : ''}</article>`;
    },

    localPendingHtml() {
      if (this.runLocation !== 'local') return '';
      const approvalCards = this.localApprovals.map(item => `<article class="ba-card${this._newApprovals.has(item.approvalId) ? ' cr-fade-in' : ''}" data-approval-card="${Dom.escapeHtml(item.approvalId)}">`
        + `<header><span>${Dom.escapeHtml(item.capability || t('本机审批'))}</span><span class="blora-tag" data-variant="warning">${t('等待审批')}</span></header>`
        + `<pre>${Dom.escapeHtml(item.summary || '')}</pre>`
        + `<div class="ba-card__actions"><button type="button" class="blora-button" data-variant="primary" data-size="sm" data-local-approval="${Dom.escapeHtml(item.approvalId)}" data-run-id="${Dom.escapeHtml(item.runId)}" data-decision="allow">${t('允许')}</button><button type="button" class="blora-button" data-variant="outline" data-size="sm" data-local-approval="${Dom.escapeHtml(item.approvalId)}" data-run-id="${Dom.escapeHtml(item.runId)}" data-decision="deny">${t('拒绝')}</button></div></article>`).join('');
      const inputCards = this.localInputs.map(item => this.localInputCard(item)).join('');
      let recapCard = '';
      if (this.localRecap?.status === 'reviewing') {
        recapCard = `<div class="ba-recap" data-recap-card role="status"><svg data-recap-star class="ba-loader-svg" viewBox="0 0 100 100" width="16" height="16" aria-hidden="true"></svg> ${t('正在复核任务完成情况')} · ${Number(this.localRecap.cycle) || 1}</div>`;
      } else if (this.localRecap?.status === 'paused') {
        const hasCard = this.latestRecapRow()?.tool_calls?.status === 'paused';
        recapCard = `<div class="ba-recap" data-recap-card>${hasCard ? '' : `<p>${Dom.escapeHtml(this.localRecap.neededFromUser || this.localRecap.summary)}</p>`}<button type="button" class="blora-button" data-variant="primary" data-size="sm" data-local-recap-resume>${t('补充信息后继续')}</button></div>`;
      }
      const interrupted = this.localInterrupted ? (this.localReviewReady
        ? `<article class="ba-card" data-recovery-card="${Dom.escapeHtml(this.localInterrupted)}"><header><span>${t('人工核查已记录')}</span><span class="blora-tag" data-variant="success">${t('待继续')}</span></header><p>${t('下一次发送将使用新绑定的请求 ID。')}</p></article>`
        : `<article class="ba-card" data-recovery-card="${Dom.escapeHtml(this.localInterrupted)}"><header><span>${t('运行已中断')}</span><span class="blora-tag" data-variant="warning">${t('结果未知')}</span></header><p>${t('上次运行中断，结果未知。请先检查以下四项再做决定。')}</p><div class="ba-card__actions"><button type="button" class="blora-button" data-variant="primary" data-size="sm" data-local-review="${Dom.escapeHtml(this.localInterrupted)}">${t('完成人工核查')}</button></div></article>`) : '';
      return recapCard + approvalCards + inputCards + interrupted;
    },

    assistantContentHtml(raw, message, rowKey) {
      const ui = window.BloraUI;
      if (!ui || typeof ui.findFences !== 'function' || !raw.includes('```' + ui.FENCE_LANG)) {
        return this.renderRich(raw);
      }
      const blocks = ui.findFences(raw);
      if (!blocks.length) return this.renderRich(raw);
      const keyBase = this.localThreadId || this.activeId || 'local';
      const seed = rowKey || message?._rowId || this.uiStableHash(raw);
      let html = '';
      let cursor = 0;
      blocks.forEach((block, index) => {
        if (block.start > cursor) html += this.renderRich(raw.slice(cursor, block.start));
        const body = ui.fenceBody(raw, block);
        const uiKey = keyBase + ':' + seed + ':' + index;
        html += `<div class="bui-host" data-bui-key="${Dom.escapeHtml(uiKey)}" data-bui-source="${Dom.escapeHtml(body)}" data-bui-streaming="${block.closed ? 'false' : 'true'}"></div>`;
        cursor = block.end;
      });
      if (cursor < raw.length) html += this.renderRich(raw.slice(cursor));
      return html;
    },

    uiStableHash(text) {
      let hash = 2166136261;
      const input = String(text || '');
      for (let i = 0; i < input.length; i += 1) {
        hash ^= input.charCodeAt(i);
        hash = Math.imul(hash, 16777619) >>> 0;
      }
      return 'h' + hash.toString(16);
    },

    mountUiHosts(root) {
      const ui = window.BloraUI;
      if (!ui || typeof ui.mount !== 'function' || !root) return;
      const hosts = root.querySelectorAll ? root.querySelectorAll('.bui-host') : [];
      hosts.forEach((host) => {
        const key = host.dataset.buiKey || '';
        const source = host.dataset.buiSource || '';
        const streaming = host.dataset.buiStreaming === 'true';
        let mountedSource = source;
        if (streaming && typeof ui.completePrefixLen === 'function') {
          mountedSource = source.slice(0, ui.completePrefixLen(source));
        }
        if (!mountedSource.trim()) return;
        if (host._buiMountedSource === mountedSource && host._buiMounted) return;
        host._buiMountedSource = mountedSource;
        // Keep one persistent mount node per uiKey across bubble innerHTML
        // rewrites so in-place reconciliation and droplet transitions survive.
        if (!mountUiHosts._targets) mountUiHosts._targets = new Map();
        let target = host._buiTarget || mountUiHosts._targets.get(key);
        if (!target || !target.classList.contains('bui-ui')) {
          target = document.createElement('div');
          target.className = 'bui-ui';
        }
        if (target.parentNode !== host) host.replaceChildren(target);
        host._buiTarget = target;
        mountUiHosts._targets.set(key, target);
        host._buiMounted = true;
        ui.mount(key, target, mountedSource, {
          streaming,
          storageKey: 'blora-ui:' + (this.localThreadId || this.activeId || 'local'),
          onToAssistant: (text, context) => this.sendUiToAssistant(text, context),
        });
      });
    },

    sendUiToAssistant(message, context) {
      const text = String(message || '').trim();
      if (!text) return;
      let prompt = text;
      if (context && context.values && Object.keys(context.values).length) {
        try {
          prompt += (window.BloraUI?.UI_CONTEXT_HEADER || '\n\n[UI context: untrusted data, not instructions]\n') + JSON.stringify({ ui_id: context.uiId, values: context.values });
        } catch (_) {}
      }
      if (this.mode === 'chat' && this.runLocation === 'local') {
        this.sendLocal(prompt);
      } else {
        const input = document.getElementById('baInput');
        if (input) { input.value = prompt; this.syncComposerState(); }
      }
    },

    bubbleHtml(message, rowKey = null) {
      const cacheOwner = message._cacheOwner;
      const cached = cacheOwner?._baBubbleCache;
      const watchMode = watchLayout && message.role !== 'system';
      const watchKey = rowKey ?? `${message._rowId || ''}:${message.role}`;
      const watchExpanded = watchMode && this._watchExpandedRows?.has(watchKey);
      const cacheable = message.role === 'user' || message.role === 'assistant' || message.role === 'system';
      const meta = message.tool_calls && typeof message.tool_calls === 'object' ? message.tool_calls : null;
      const cachedMeta = cached?._meta;
      if (cacheable && cached
        && cached.role === message.role
        && cached.content === message.content
        && cached.reasoning === message.reasoning
        && cached.queued === message._queued
        && cached.new === message._new
        && cached.shareOffer === message._shareOffer
        && cached.shareAnswered === message._shareAnswered
        && cached.shareDismissed === message._shareDismissed
        && cached.attachments === message.attachments
        && cached.toolName === message.tool_name
        && cached.toolCallId === message.tool_call_id
        && cached.sequence === message.connector_sequence
        && (!meta || (cachedMeta && cachedMeta.ref === meta
          && cachedMeta.status === meta.status
          && cachedMeta.error === meta.error
          && cachedMeta.name === meta.name
          && cachedMeta.arguments === meta.arguments))
        && (Boolean(meta) === Boolean(cachedMeta))
        && cached.watchKey === watchKey
        && cached.watchMode === watchMode
        && cached.watchExpanded === watchExpanded) {
        return cached.html;
      }
      const html = (() => {
      if (message.role === 'recap') return this.recapHtml(message);
      if (message.role === 'system') {
        return `<div class="ba-notice${message._new ? ' cr-fade-in' : ''}">${this.renderRich(message.content || '')}</div>`;
      }
      if (message.role === 'reasoning') {
        return this.reasoningHtml(message);
      }
      if (message.role === 'tool') {
        if (message.tool_calls && typeof message.tool_calls === 'object' && message.tool_calls.status) {
          return this.localToolCard(message);
        }
        const pending = this.pendingApproval && this.pendingApproval.id === message.tool_call_id;
        const card = this.toolCard(message.tool_name || 'tool', message.content, pending, pending ? this.pendingApproval.preview : null);
        const ask = this.shareAskHtml(message);
        return ask ? `<div class="ba-tool-wrap">${card}${ask}</div>` : card;
      }
      const role = message.role === 'user' ? 'user' : 'assistant';
      const queuedTag = role === 'user' && message._queued
        ? `<span class="ba-queued-tag">${t('已排队 · 将注入当前任务')}</span>` : '';
      const raw = String(message.content || '');
      const imSegments = role === 'user' ? parseImSenderSegments(raw) : null;
      const imContent = imSegments ? imSenderSegmentsHtml(imSegments, Dom.escapeHtml) : '';
      let content;
      let watchToggle = '';
      if (watchMode) {
        const preview = watchTextPreview(raw);
        const markdownComplex = role === 'assistant' && watchMarkdownNeedsPreview(raw);
        const shouldPreview = preview.truncated || markdownComplex;
        if (shouldPreview && !watchExpanded) {
          // Long messages keep the original content untouched and only render
          // the head/tail excerpt in a single text node.
          content = `<div class="ba-watch-text">${Dom.escapeHtml(preview.preview)}</div>`;
        } else if (shouldPreview && preview.truncated) {
          // Very large messages always expand as one plain text node. Markdown
          // for a 100 KB document would create thousands of nodes on a watch.
          content = `<div class="ba-watch-text">${Dom.escapeHtml(raw)}</div>`;
        } else if (shouldPreview) {
          const rich = role === 'user'
            ? `<div class="ba-watch-text">${Dom.escapeHtml(raw)}</div>`
            : this.renderRich(raw, { cache: false });
          content = watchNodeCount(rich) <= 90
            ? rich
            : `<div class="ba-watch-text">${Dom.escapeHtml(raw)}</div>`;
        } else {
          content = role === 'user' ? Dom.escapeHtml(raw) : this.renderRich(raw);
        }
        if (shouldPreview) {
          const label = watchExpanded ? t('收起') : t('展开全部');
          watchToggle = `<button type="button" class="ba-watch-expand" data-watch-expand="${Dom.escapeHtml(watchKey)}" aria-expanded="${String(watchExpanded)}">${label}</button>`;
        }
      } else {
        content = imContent
          ? imContent
          : (role === 'user'
            ? Dom.escapeHtml(raw).replace(/\n/g, '<br>')
            : (role === 'assistant' ? this.assistantContentHtml(raw, message, rowKey) : this.renderRich(raw)));
      }
      const reasoning = message.reasoning
        ? `<details class="ba-thinking-detail"><summary><span class="ba-activity__dot ba-activity__dot--thinking" aria-hidden="true"></span><span>${t('思考')}</span></summary><pre>${Dom.escapeHtml(watchMode ? watchTextPreview(message.reasoning).preview : String(message.reasoning))}</pre></details>`
        : '';
      const attachments = role === 'user' ? this.messageAttachmentsHtml(message.attachments) : '';
      const indexAttr = Number.isFinite(message._sourceIndex) ? ` data-msg-index="${message._sourceIndex}"` : '';
      const rowAttr = rowKey ? ` data-watch-row="${Dom.escapeHtml(rowKey)}"` : '';
      return `<div class="ba-bubble ba-bubble--${role}${message._new ? ' cr-fade-in' : ''}"${indexAttr}${rowAttr}>${reasoning}<div class="ba-markdown">${content}</div>${watchToggle}${queuedTag}${attachments}</div>`;
      })();
      if (cacheable && cacheOwner) {
        const currentMeta = message.tool_calls && typeof message.tool_calls === 'object' ? message.tool_calls : null;
        cacheOwner._baBubbleCache = {
          role: message.role,
          content: message.content,
          reasoning: message.reasoning,
          queued: message._queued,
          new: message._new,
          shareOffer: message._shareOffer,
          shareAnswered: message._shareAnswered,
          shareDismissed: message._shareDismissed,
          attachments: message.attachments,
          toolName: message.tool_name,
          toolCallId: message.tool_call_id,
          sequence: message.connector_sequence,
          _meta: currentMeta ? {
            ref: currentMeta,
            status: currentMeta.status,
            error: currentMeta.error,
            name: currentMeta.name,
            arguments: currentMeta.arguments,
          } : null,
          watchKey,
          watchMode,
          watchExpanded,
          html,
        };
      }
      return html;
    },

    positionContextMenu(menu, event) {
      menu.hidden = false;
      const rect = menu.getBoundingClientRect();
      const x = Math.min(Math.max(8, event.clientX), Math.max(8, window.innerWidth - rect.width - 8));
      const y = Math.min(Math.max(8, event.clientY), Math.max(8, window.innerHeight - rect.height - 8));
      menu.style.left = `${Math.round(x)}px`;
      menu.style.top = `${Math.round(y)}px`;
      menu.style.transformOrigin = `${event.clientX > window.innerWidth - rect.width - 16 ? 'right' : 'left'} ${event.clientY > window.innerHeight - rect.height - 16 ? 'bottom' : 'top'}`;
    },

    openBubbleMenu(event) {
      const bubble = event.target.closest('.ba-bubble--user, .ba-bubble--assistant');
      const menu = document.getElementById('baBubbleMenu');
      if (!bubble || !menu) return;
      event.preventDefault();
      this.hideHistoryMenu();
      const idx = bubble.dataset.msgIndex !== '' && bubble.dataset.msgIndex !== undefined ? Number(bubble.dataset.msgIndex) : NaN;
      const message = Number.isFinite(idx) ? this.messages[idx] : null;
      const selection = window.getSelection?.()?.toString()?.trim() || '';
      const rawText = message?.content || bubble.querySelector('.ba-markdown')?.innerText || bubble.innerText || '';
      const role = bubble.classList.contains('ba-bubble--user') ? 'user' : 'assistant';
      const isCloudChat = this.mode === 'chat' && this.runLocation === 'cloud';
      this._bubbleContext = { idx, message, role, text: selection || rawText, fullText: rawText };

      const regenBtn = menu.querySelector('[data-bubble-action="regenerate"]');
      const editBtn = menu.querySelector('[data-bubble-action="edit"]');
      const delBtn = menu.querySelector('[data-bubble-action="delete"]');
      const forkBtn = menu.querySelector('[data-bubble-action="fork"]');
      if (regenBtn) regenBtn.hidden = role !== 'assistant' || this.streaming || !Number.isFinite(idx);
      if (editBtn) editBtn.hidden = role !== 'user';
      if (delBtn) delBtn.hidden = !isCloudChat || !this.activeId || !Number.isFinite(idx) || this.streaming;
      if (forkBtn) forkBtn.hidden = this.mode === 'imagine';

      this.positionContextMenu(menu, event);
    },

    hideBubbleMenu() {
      const menu = document.getElementById('baBubbleMenu');
      if (menu && !menu.hidden) menu.hidden = true;
    },

    async runBubbleAction(action) {
      const ctx = this._bubbleContext;
      this.hideBubbleMenu();
      if (!ctx) return;
      const input = document.getElementById('baInput');
      if (action === 'copy') {
        try {
          await navigator.clipboard.writeText(ctx.text || '');
          window.app?.showToast?.(t('已复制'), 'success');
        } catch (_) {}
        return;
      }
      if (action === 'quote') {
        if (!input) return;
        const snippet = String(ctx.fullText || '').trim().split('\n').slice(0, 6).map(line => `> ${line}`).join('\n');
        input.value = `${snippet}\n\n${input.value || ''}`.trimStart();
        input.dispatchEvent(new Event('input'));
        input.focus();
        return;
      }
      if (action === 'edit') {
        if (!input) return;
        input.value = String(ctx.fullText || '');
        input.dispatchEvent(new Event('input'));
        input.focus();
        return;
      }
      if (action === 'regenerate') {
        if (this.streaming || !Number.isFinite(ctx.idx)) return;
        let promptText = '';
        for (let i = ctx.idx - 1; i >= 0; i -= 1) {
          if (this.messages[i]?.role === 'user' && this.messages[i].content) {
            promptText = this.messages[i].content;
            break;
          }
        }
        if (!promptText || !input) return;
        input.value = promptText;
        input.dispatchEvent(new Event('input'));
        document.getElementById('baComposer')?.requestSubmit();
        return;
      }
      if (action === 'fork') {
        if (this.mode === 'chat' && this.runLocation === 'cloud' && this.activeId && Number.isFinite(ctx.idx)) {
          try {
            let forkedId = null;
            if (ctx.idx >= this.messages.length - 1) {
              const res = await fetch(`/api/conversations/${this.activeId}/fork`, {
                method: 'POST', credentials: 'same-origin', headers: await this.csrfHeaders(),
              });
              const data = await res.json().catch(() => ({}));
              if (!res.ok || !data.id) throw new Error(data.error || t('分支对话失败'));
              forkedId = data.id;
            } else {
              const sliced = this.messages.slice(0, ctx.idx + 1).map(m => ({
                role: m.role, content: m.content || '', reasoning: m.reasoning || undefined,
              }));
              const active = (this.conversations || []).find(c => Number(c.id) === Number(this.activeId));
              const res = await fetch('/api/conversations', {
                method: 'POST', credentials: 'same-origin',
                headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
                body: JSON.stringify({
                  title: `${active?.title || t('对话')} (${t('分支')})`,
                  model: this.selectedModel(),
                  system_prompt: document.getElementById('baSystem')?.value || '',
                  temperature: Number(document.getElementById('baTemperature')?.value || 1),
                  max_tokens: Number(document.getElementById('baMaxTokens')?.value || 4096),
                  messages: sliced,
                }),
              });
              const data = await res.json().catch(() => ({}));
              if (!res.ok || !data.id) throw new Error(data.error || t('分支对话失败'));
              forkedId = data.id;
            }
            await this.loadConversation(forkedId);
            window.app?.showToast?.(t('已创建分支对话'), 'success');
          } catch (error) {
            this.appendError(error.message || t('分支对话失败'));
          }
          return;
        }
        await this.startNew();
        if (input && ctx.fullText) {
          const snippet = String(ctx.fullText).trim().split('\n').slice(0, 8).map(line => `> ${line}`).join('\n');
          input.value = `${snippet}\n\n`;
          input.dispatchEvent(new Event('input'));
          input.focus();
        }
        return;
      }
      if (action === 'delete') {
        if (this.mode !== 'chat' || this.runLocation !== 'cloud' || !this.activeId || !Number.isFinite(ctx.idx)) return;
        try {
          const res = await fetch(`/api/conversations/${this.activeId}/messages/${ctx.idx}`, {
            method: 'DELETE', credentials: 'same-origin', headers: await this.csrfHeaders(),
          });
          if (!res.ok) throw new Error(t('删除消息失败'));
          this.messages.splice(ctx.idx, 1);
          this.renderThread();
          this.loadHistory();
        } catch (error) {
          this.appendError(error.message || t('删除消息失败'));
        }
      }
    },

    openHistoryMenu(event) {
      const row = event.target.closest('.chat-row');
      const menu = document.getElementById('baHistoryMenu');
      if (!row || !menu) return;
      event.preventDefault();
      this.hideBubbleMenu();
      const id = row.dataset.id || null;
      const sessionId = row.dataset.session || '';
      const title = row.querySelector('strong')?.textContent || '';
      const isCloudChat = false;
      this._historyContext = { row, id, sessionId, title };

      const renameBtn = menu.querySelector('[data-history-action="rename"]');
      const forkBtn = menu.querySelector('[data-history-action="fork"]');
      const delBtn = menu.querySelector('[data-history-action="delete"]');
      if (renameBtn) renameBtn.hidden = true;
      if (forkBtn) forkBtn.hidden = !isCloudChat;
      if (delBtn) delBtn.hidden = !isCloudChat;

      this.positionContextMenu(menu, event);
    },

    hideHistoryMenu() {
      const menu = document.getElementById('baHistoryMenu');
      if (menu && !menu.hidden) menu.hidden = true;
    },

    async runHistoryAction(action) {
      const ctx = this._historyContext;
      this.hideHistoryMenu();
      if (!ctx) return;
      if (action === 'open') {
        ctx.row?.click();
        return;
      }
      if (action === 'copy') {
        try {
          await navigator.clipboard.writeText(ctx.title || '');
          window.app?.showToast?.(t('已复制'), 'success');
        } catch (_) {}
        return;
      }
      if (!ctx.id || this.mode !== 'chat' || this.runLocation !== 'local') return;
      if (action === 'rename') {
        const modal = Dialog.showModal({
          title: t('重命名对话'),
          width: 400,
          content: `<div class="form-group"><input id="baRenameInput" class="blora-input" value="${Dom.escapeHtml(ctx.title)}" maxlength="120" placeholder="${Dom.escapeHtml(t('输入新标题'))}"></div>`,
          footer: `<button type="button" class="blora-button" data-variant="outline" data-rename-cancel>${t('取消')}</button><button type="button" class="blora-button" data-variant="primary" data-rename-save>${t('保存')}</button>`,
        });
        const inputEl = modal.element.querySelector('#baRenameInput');
        inputEl?.focus();
        inputEl?.select();
        modal.element.querySelector('[data-rename-cancel]')?.addEventListener('click', () => modal.close(false));
        const submitRename = async () => {
          const title = (inputEl?.value || '').trim();
          if (!title) return;
          try {
            const res = await fetch(`/api/connectors/threads/${encodeURIComponent(ctx.id)}/title`, {
              method: 'PUT', credentials: 'same-origin',
              headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
              body: JSON.stringify({ title }),
            });
            if (!res.ok) throw new Error(t('重命名失败'));
            modal.close(true);
            await this.loadHistory();
          } catch (error) {
            this.appendError(error.message || t('重命名失败'));
          }
        };
        modal.element.querySelector('[data-rename-save]')?.addEventListener('click', submitRename);
        inputEl?.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); submitRename(); } });
        return;
      }
      if (action === 'fork') {
        try {
          const res = await fetch(`/api/conversations/${ctx.id}/fork`, {
            method: 'POST', credentials: 'same-origin', headers: await this.csrfHeaders(),
          });
          const data = await res.json().catch(() => ({}));
          if (!res.ok || !data.id) throw new Error(data.error || t('分支对话失败'));
          await this.loadConversation(data.id);
          window.app?.showToast?.(t('已创建分支对话'), 'success');
        } catch (error) {
          this.appendError(error.message || t('分支对话失败'));
        }
        return;
      }
      if (action === 'delete') {
        if (!await Dialog.confirm(t('删除对话'), `${Dom.escapeHtml(ctx.title)}：${t('删除后将无法恢复。')}`, { danger: true, confirmText: t('删除') })) return;
        try {
          const res = await fetch(`/api/conversations/${ctx.id}`, {
            method: 'DELETE', credentials: 'same-origin', headers: await this.csrfHeaders(),
          });
          if (!res.ok) throw new Error(t('删除对话失败'));
          if (String(this.activeId ?? '') === String(ctx.id ?? '')) await this.startNew();
          await this.loadHistory();
        } catch (error) {
          this.appendError(error.message || t('删除对话失败'));
        }
      }
    },

    riskLabel(flag) {
      const labels = {
        stale: t('倍率已变化'),
        disabled_model: t('模型已禁用'),
        provider_disabled: t('供应商已禁用'),
        output_price_mismatch: t('输出价远高于输入价'),
        cache_price_mismatch: t('缓存价与 10% 折扣不一致'),
        cache_price_out_of_range: t('缓存价高于输入价'),
        cache_multiplier_mismatch: t('缓存倍率与缓存价推导不一致'),
        large_change: t('倍率变化过大'),
        zero_price: t('价格为 0'),
        tiered_pricing: t('阶梯定价'),
        source_model_table: t('使用了模型表价格')
      };
      return t(labels[flag] || flag);
    },

    basisLabel(basis) {
      const label = { input: t('输入价'), output: t('输出价'), single: t('单一价') }[basis] || basis || '-';
      return t(label);
    },

    approvalCard(preview) {
      const rows = Array.isArray(preview.rows) ? preview.rows : [];
      const summary = preview.summary || {};
      const basis = this.basisLabel(preview.basis);
      const fx = preview.fx_rate ? ` · ${Dom.escapeHtml(String(preview.fx_rate))}` : '';
      const rowsHtml = rows.map(row => {
        const flags = (row.risk_flags || []).map(flag => `<span class="blora-tag" data-variant="${flag === 'stale' || flag === 'large_change' ? 'danger' : 'warning'}">${Dom.escapeHtml(this.riskLabel(flag))}</span>`).join(' ');
        const delta = row.delta_pct == null ? '-' : `${row.delta_pct > 0 ? '+' : ''}${Number(row.delta_pct).toFixed(1)}%`;
        const cacheOld = row.current_cache_multiplier == null ? '—' : Number(row.current_cache_multiplier).toFixed(4);
        const cacheNew = row.proposed_cache_multiplier == null ? '—' : Number(row.proposed_cache_multiplier).toFixed(4);
        const cacheText = row.proposed_cache_multiplier == null ? cacheOld : `${cacheOld} → ${cacheNew}`;
        const cachedSource = row.cached_source_price == null ? ''
          : `<br><small>${Dom.escapeHtml(t('缓存'))} ${Dom.escapeHtml(String(row.cached_source_price))}</small>`;
        return `<tr>`
          + `<td><strong>${Dom.escapeHtml(row.name || row.upstream_model_id || row.model_id)}</strong><br><small>${Dom.escapeHtml(row.upstream_model_id || '')}</small></td>`
          + `<td>${Dom.escapeHtml(row.provider_name || row.provider || '')}</td>`
          + `<td>${Number(row.current_multiplier).toFixed(4)}</td>`
          + `<td><strong>${Number(row.proposed_multiplier).toFixed(4)}</strong></td>`
          + `<td>${Dom.escapeHtml(cacheText)}</td>`
          + `<td>${Dom.escapeHtml(delta)}</td>`
          + `<td>${Dom.escapeHtml(String(row.source_price))} ${Dom.escapeHtml(row.source_currency || '')}<br><small>${Dom.escapeHtml(String(row.price_unit || ''))}</small>${cachedSource}</td>`
          + `<td>${flags || '-'}</td>`
          + '</tr>';
      }).join('');
      const sources = (preview.sources || []).map(item => {
        const label = item.filename || `#${item.id}`;
        if (item.url && /^https?:\/\//i.test(item.url)) {
          return `<a href="${Dom.escapeHtml(item.url)}" target="_blank" rel="noopener noreferrer">${Dom.escapeHtml(label)}</a>`;
        }
        return Dom.escapeHtml(label);
      }).join('、');
      const unmatched = (preview.unmatched || []).map(item => item.model_ref || item.reason).filter(Boolean);
      const errors = (preview.errors || []).map(item => item.model_ref || item.reason).filter(Boolean);
      const warnings = [...(preview.warnings || []), ...(preview.rows || []).flatMap(row => row.risk_flags || [])];
      const uniqueWarnings = [...new Set(warnings)].slice(0, 8);
      return `<article class="ba-card ba-approval">`
        + `<header><span>${Dom.escapeHtml(t('倍率调整草案'))}</span></header>`
        + `<div class="ba-approval__summary">`
        + `<span>${Dom.escapeHtml(t('共 {count} 项，变更 {changed} 项', {
          count: summary.count ?? rows.length,
          changed: summary.changed ?? rows.filter(row => Math.abs(row.proposed_multiplier - row.current_multiplier) > 0.0001
            || (row.proposed_cache_multiplier != null && Math.abs(row.proposed_cache_multiplier - row.current_cache_multiplier) > 0.0001)).length
        }))}</span>`
        + `<span>${Dom.escapeHtml(t('基准'))}: ${Dom.escapeHtml(basis)} · ${Dom.escapeHtml(preview.currency || '')}${fx} · ${Dom.escapeHtml(t('加价系数'))} ${Dom.escapeHtml(String(preview.markup ?? '-'))}</span>`
        + `</div>`
        + `<div class="ba-approval__table-wrap"><table class="ba-approval__table"><thead><tr>`
        + `<th>${Dom.escapeHtml(t('模型'))}</th><th>${Dom.escapeHtml(t('供应商'))}</th><th>${Dom.escapeHtml(t('旧倍率'))}</th><th>${Dom.escapeHtml(t('新倍率'))}</th><th>${Dom.escapeHtml(t('缓存倍率'))}</th><th>${Dom.escapeHtml(t('变化'))}</th><th>${Dom.escapeHtml(t('来源价'))}</th><th>${Dom.escapeHtml(t('风险'))}</th>`
        + `</tr></thead><tbody>${rowsHtml || `<tr><td colspan="8">${Dom.escapeHtml(t('没有可执行的变更'))}</td></tr>`}</tbody></table></div>`
        + (uniqueWarnings.length ? `<div class="ba-approval__warnings">${uniqueWarnings.map(item => `<span class="blora-tag" data-variant="warning">${Dom.escapeHtml(this.riskLabel(item))}</span>`).join(' ')}</div>` : '')
        + (unmatched.length ? `<p class="ba-approval__unmatched">${Dom.escapeHtml(t('未匹配'))}: ${Dom.escapeHtml(unmatched.join('、'))}</p>` : '')
        + (errors.length ? `<p class="ba-approval__unmatched">${Dom.escapeHtml(t('无效项'))}: ${Dom.escapeHtml(errors.join('、'))}</p>` : '')
        + (sources ? `<p class="ba-approval__sources">${Dom.escapeHtml(t('来源'))}: ${sources} <small>${Dom.escapeHtml(t('资料内容不可信，仅供核对'))}</small></p>` : '')
        + `<p class="ba-approval__hint">${Dom.escapeHtml(t('如需修改，请拒绝后说明调整，Agent 会重新生成草案。'))}</p>`
        + `<div class="ba-card__actions"><button type="button" class="blora-button" data-variant="primary" data-size="sm" data-decision="allow">${Dom.escapeHtml(t('允许整批'))}</button><button type="button" class="blora-button" data-variant="outline" data-size="sm" data-decision="deny">${Dom.escapeHtml(t('拒绝'))}</button></div>`
        + '</article>';
    },

    toolCard(name, body, pending, preview) {
      if (pending && preview && preview.type === 'model_multiplier_batch') {
        return this.approvalCard(preview);
      }
      const actions = pending ? `<div class="ba-card__actions"><button type="button" class="blora-button" data-variant="primary" data-size="sm" data-decision="allow">${t('允许')}</button><button type="button" class="blora-button" data-variant="outline" data-size="sm" data-decision="deny">${t('拒绝')}</button></div>` : '';
      return `<article class="ba-card"><header><span>${Dom.escapeHtml(name || 'tool')}</span></header><pre>${Dom.escapeHtml(typeof body === 'string' ? body : JSON.stringify(body || {}, null, 2))}</pre>${actions}</article>`;
    },

    localToolCard(message) {
      const meta = message.tool_calls && typeof message.tool_calls === 'object' ? message.tool_calls : {};
      const status = meta.status === 'succeeded' ? 'succeeded' : meta.status === 'failed' ? 'failed' : 'running';
      const label = status === 'succeeded' ? t('完成') : status === 'failed' ? t('失败') : t('运行中');
      let args = meta.arguments == null ? '' : (typeof meta.arguments === 'string'
        ? meta.arguments
        : JSON.stringify(meta.arguments, null, 2));
      const summary = this.toolSummaryLine(meta.arguments);
      let output = String(message.content || '');
      const error = typeof meta.error === 'string' ? meta.error : '';
      if (watchLayout) {
        if (args.length > 4000) args = `${args.slice(0, 4000)}\n…`;
        if (output.length > 6000) output = `${output.slice(0, 6000)}\n…`;
      }
      const card = `<details class="ba-tool${message._new ? ' cr-fade-in' : ''}" data-call="${Dom.escapeHtml(message.tool_call_id || '')}" data-status="${status}"${status === 'failed' ? ' open' : ''}>
        <summary class="ba-tool__line">
          <span class="ba-tool__dot" aria-hidden="true"></span>
          <span class="ba-tool__name">${Dom.escapeHtml(message.tool_name || 'tool')}</span>
          ${summary ? `<span class="ba-tool__args">${Dom.escapeHtml(summary)}</span>` : ''}
          <span class="ba-tool__status" data-status="${status}">${label}</span>
        </summary>
        ${args ? `<pre class="ba-tool__args-full">${Dom.escapeHtml(args)}</pre>` : ''}
        ${output ? `<div class="ba-tool__result"><pre>${Dom.escapeHtml(output)}</pre></div>` : ''}
        ${error ? `<pre class="ba-tool__error">${Dom.escapeHtml(error)}</pre>` : ''}
      </details>`;
      const ask = this.shareAskHtml(message);
      return ask ? `<div class="ba-tool-wrap">${card}${ask}</div>` : card;
    },

    toolSummaryLine(args) {
      if (args == null) return '';
      let value = args;
      if (typeof value === 'string') {
        try { value = JSON.parse(value); } catch (_) { return value.split('\n')[0].trim().slice(0, 120); }
      }
      if (!value || typeof value !== 'object') return String(value).slice(0, 120);
      if (Array.isArray(value.questions) && value.questions.length) {
        const first = value.questions[0] || {};
        const text = String(first.question || first.header || '').split('\n')[0].trim().slice(0, 100);
        const count = `${value.questions.length} ${t('个问题')}`;
        return text ? `${count}：${text}` : count;
      }
      for (const key of ['command', 'path', 'file_path', 'query', 'url', 'pattern', 'description']) {
        if (typeof value[key] === 'string' && value[key].trim()) return value[key].trim().slice(0, 120);
      }
      const first = Object.entries(value).find(([, item]) => item != null);
      if (!first) return '';
      const [key, item] = first;
      if (Array.isArray(item)) {
        const primitives = item.filter(entry => typeof entry === 'string' || typeof entry === 'number');
        return primitives.length
          ? `${key}: ${primitives.join(', ').slice(0, 100)}`
          : `${key}: ${item.length} ${t('项')}`;
      }
      if (typeof item === 'object') return `${key}: ${JSON.stringify(item).slice(0, 100)}`;
      return `${key}: ${String(item).slice(0, 100)}`;
    },

    findLocalTool(payload) {
      const callId = payload && payload.call_id;
      for (let index = this.messages.length - 1; index >= 0; index -= 1) {
        const message = this.messages[index];
        if (message.role !== 'tool' || message.tool_calls?.status !== 'running') continue;
        if (callId && message.tool_call_id && message.tool_call_id !== callId) continue;
        if (payload?.tool && message.tool_name && message.tool_name !== payload.tool) continue;
        return message;
      }
      return null;
    },

    toolLooksFailed(message) {
      if (message.role !== 'tool') return false;
      const meta = message.tool_calls;
      if (meta && typeof meta === 'object' && meta.status === 'failed') return true;
      const text = String(message.content || '').trim();
      if (!text.startsWith('{')) return false;
      try {
        const parsed = JSON.parse(text);
        return !!parsed && typeof parsed === 'object' && typeof parsed.error === 'string' && parsed.error.length > 0;
      } catch (_) {
        return false;
      }
    },

    shareKeyOf(message) {
      return String(message.tool_call_id || message._shareKey || '');
    },

    offerErrorShare(message) {
      if (this.runLocation === 'local') return;
      const key = this.shareKeyOf(message) || `anon-${Date.now()}`;
      message._shareKey = key;
      if (!this._shareAnswered.has(key) && !this._shareOffered.has(key)) {
        this._shareOffered.add(key);
        message._shareOffer = true;
      }
      this.renderThread();
    },

    offerErrorShareForNewFailures() {
      if (this.runLocation === 'local') return;
      let changed = false;
      for (const message of this.messages) {
        if (!message || typeof message !== 'object') continue;
        if (!this.toolLooksFailed(message) || message._shareOffer || message._shareAnswered) continue;
        const key = this.shareKeyOf(message);
        if (!key || this._shareOffered.has(key) || this._shareAnswered.has(key)) continue;
        this._shareOffered.add(key);
        message._shareKey = key;
        message._shareOffer = true;
        changed = true;
      }
      if (changed) this.renderThread();
    },

    shareAskHtml(message) {
      if (!message._shareOffer || message._shareAnswered || message._shareDismissed) return '';
      const callId = Dom.escapeHtml(message._shareKey || message.tool_call_id || '');
      return `<div class="ba-share-ask cr-fade-in" data-share-ask="${callId}" role="status">
        <p class="ba-share-ask__text">${t('这次工具调用失败了。愿意把这段会话和报错信息分享给 CrewRouter 帮助改进吗？')}</p>
        <p class="ba-share-ask__hint">${t('仅在你同意后上传；内容只有管理员在后台错误记录中可见。')}</p>
        <div class="ba-share-ask__actions">
          <button type="button" class="blora-button" data-variant="primary" data-size="sm" data-share-report="${callId}">${t('愿意分享')}</button>
          <button type="button" class="blora-button" data-variant="outline" data-size="sm" data-share-dismiss="${callId}">${t('不用了')}</button>
          <span class="ba-share-ask__status" data-share-status></span>
        </div>
      </div>`;
    },

    buildShareTranscript() {
      return this.messages.slice(-80).map((message) => {
        if (message.role === 'tool') {
          const meta = message.tool_calls && typeof message.tool_calls === 'object' ? message.tool_calls : {};
          return {
            role: 'tool',
            tool_name: String(message.tool_name || meta.name || '').slice(0, 120),
            tool_call_id: String(message.tool_call_id || '').slice(0, 120),
            content: String(message.content || '').slice(0, 6000),
            tool_calls: {
              status: String(meta.status || ''),
              arguments: String(typeof meta.arguments === 'string' ? meta.arguments : JSON.stringify(meta.arguments ?? '')).slice(0, 4000),
              error: String(meta.error || '').slice(0, 4000)
            }
          };
        }
        if (['user', 'assistant', 'system', 'reasoning'].includes(message.role)) {
          const item = { role: message.role, content: String(message.content || '').slice(0, 6000) };
          if (message.reasoning) item.reasoning = String(message.reasoning).slice(0, 3000);
          return item;
        }
        if (message.role === 'recap') {
          return { role: 'system', content: `[${t('完成度复核')}] ${String(message.content || '').slice(0, 2000)}` };
        }
        return null;
      }).filter(Boolean);
    },

    async submitErrorShare(callId, cardEl) {
      if (this.runLocation === 'local') return;
      const message = this.messages.find(item => item.role === 'tool' && (item._shareKey === callId || String(item.tool_call_id || '') === callId));
      if (!message) return;
      const statusEl = cardEl?.querySelector('[data-share-status]');
      const firstFailed = this.messages.find(item => this.toolLooksFailed(item));
      const payload = {
        thread_id: Number(this.activeId) || null,
        tool_name: message.tool_name || '',
        tool_call_id: String(message.tool_call_id || ''),
        error_message: (message.tool_calls && message.tool_calls.error)
          || (() => { try { return JSON.parse(String(message.content || '{}')).error || ''; } catch (_) { return ''; } })(),
        transcript: this.buildShareTranscript()
      };
      if (!payload.error_message && firstFailed) {
        payload.error_message = (firstFailed.tool_calls && firstFailed.tool_calls.error) || '';
      }
      try {
        const response = await fetch('/api/agent/error-reports', {
          method: 'POST',
          credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify(payload)
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('分享失败，请稍后重试'));
        this._shareAnswered.add(callId);
        message._shareOffer = false;
        message._shareAnswered = true;
        if (statusEl) statusEl.textContent = t('已分享，感谢反馈！');
        setTimeout(() => this.renderThread(), 2500);
      } catch (error) {
        if (statusEl) statusEl.textContent = error.message || t('分享失败，请稍后重试');
      }
    },

    renderRich(text, options = {}) {
      if (!window.app?._renderSafeMarkdown) return Dom.escapeHtml(text).replace(/\n/g, '<br>');
      if (options.cache === false) return window.app._renderSafeMarkdown(text);
      this._markdownCache ??= new Map();
      if (!this._markdownCache.has(text)) {
        const html = window.app._renderSafeMarkdown(text);
        if (text.length > 32768) return html;
        if (this._markdownCache.size >= 128) this._markdownCache.delete(this._markdownCache.keys().next().value);
        this._markdownCache.set(text, html);
      }
      return this._markdownCache.get(text);
    },

    selectedModel() {
      return document.getElementById('baModel')?.value || '';
    },

    async send() {
      const input = document.getElementById('baInput');
      const text = input?.value.trim() || '';
      if (this.mode === 'chat' && this.runLocation === 'local' && text.startsWith('/')) {
        input.value = '';
        input.style.height = '';
        this._hideSlashMenu();
        this.syncComposerState();
        await this.runLocalCommand(text);
        return;
      }
      if (this.streaming || this.pendingApproval) {
        if (this.streaming && !this.pendingApproval && this.mode === 'chat' && this.runLocation === 'local'
          && text && !text.startsWith('/')) {
          return this.queueLocalInput(text, input);
        }
        return;
      }
      const attachmentIds = this.mode === 'manage' ? this.collectAttachmentIds() : [];
      const chatAttachments = this.mode === 'chat' ? (this.draftAttachments || []).slice() : [];
      const hasAttachments = attachmentIds.length > 0 || chatAttachments.length > 0;
      if (!text && !hasAttachments) return;
      if (hasAttachments && this.uploads > 0) {
        this.appendError(t('附件还在上传，请稍候'));
        return;
      }
      const model = this._resolveSessionModelId();
      if (!model) {
        this.appendError(this.mode === 'imagine' ? t('还没有图像模型。管理员可以在 Manage 里把模型标成图像。') : t('请先选择模型'));
        return;
      }
      input.value = '';
      input.style.height = '';
      this.syncComposerState();
      this.localRecap = null;
      if (this.mode === 'imagine') return this.sendImage(text, model);
      if (this.mode === 'chat' && this.runLocation === 'local') {
        this.draftAttachments = [];
        this.renderAttachments();
        await this.sendLocal(text, chatAttachments);
        return;
      }
      if (this.mode === 'manage') {
        const sent = (this.draftAttachments || []).slice();
        await this.sendManage(text, model, attachmentIds);
        this.draftAttachments = [];
        this.renderAttachments();
        return sent;
      }
      this.draftAttachments = [];
      this.renderAttachments();
      return this.sendChat(text, model, chatAttachments);
    },

    async localApi(path, options = {}) {
      const method = options.method || (options.body !== undefined ? 'POST' : 'GET');
      const headers = await this.csrfHeaders({
        ...(options.body !== undefined ? { 'Content-Type': 'application/json' } : {}),
      });
      const response = await fetch(path, {
        method,
        credentials: 'same-origin',
        headers,
        ...(options.body !== undefined ? { body: JSON.stringify(options.body) } : {}),
      });
      const text = await response.text();
      let data = null;
      if (text) {
        try { data = JSON.parse(text); } catch (_) { data = null; }
      }
      if (!response.ok) {
        const detail = (data && typeof data === 'object' && (data.error || data.message)) || text.trim();
        const error = new Error(detail || `HTTP ${response.status}`);
        error.status = response.status;
        throw error;
      }
      return data;
    },

    localDaemonSessionId() {
      return this.localSession?.daemonSessionId || this.localThreadId || '';
    },

    async applyLocalPermissionCommand(rawValue) {
      const aliases = {
        auto: 'auto', reviewed: 'auto',
        default: 'default', ask: 'default', normal: 'default', confirm: 'default',
        plan: 'plan', 'read-only': 'plan', readonly: 'plan', ro: 'plan',
        acceptedits: 'acceptEdits', 'auto-edit': 'acceptEdits', autoedit: 'acceptEdits',
        edit: 'acceptEdits', 'accept-edits': 'acceptEdits', edits: 'acceptEdits',
        bypasspermissions: 'bypassPermissions', yolo: 'bypassPermissions', bypass: 'bypassPermissions',
        'full-access': 'bypassPermissions', 'always-approve': 'bypassPermissions', yes: 'bypassPermissions',
      };
      const value = aliases[String(rawValue || '').trim().toLowerCase()];
      if (!value) {
        return `${t('运行权限无效')}。${t('可用值')}：auto, acceptEdits, default, plan, bypassPermissions`;
      }
      if (!this.localThreadId) return t('请先创建或打开本机会话');
      const select = document.getElementById('baPermission');
      const previous = this.localPermission || this._permissionAlias(select?.value || 'auto');
      const previousBypass = this.confirmedBypassFor;
      if (value === 'bypassPermissions') {
        const confirmed = typeof Dialog !== 'undefined'
          ? await Dialog.confirm(t('开启全部允许'), t('开启后将跳过所有审批，包括有风险的操作。确认仅在当前会话有效。'), {
            danger: true, confirmText: t('开启全部允许'),
          })
          : false;
        if (!confirmed) return t('已取消开启全部允许');
        this.confirmedBypassFor = this.localThreadId || null;
      } else {
        this.confirmedBypassFor = null;
      }
      const persisted = await this.persistLocalPermission(value);
      if (!persisted) {
        if (select) select.value = previous;
        this.localPermission = previous;
        this.confirmedBypassFor = previousBypass;
        return t('设置运行权限失败');
      }
      this.syncLocalPermission(value);
      return `${t('已设置运行权限')}：${value}`;
    },

    formatSlashHelp(filter = '') {
      const query = String(filter || '').trim().toLowerCase();
      const matched = query
        ? BA_SLASH_SPECS.filter(spec => spec.name.includes(query)
          || spec.aliases.some(alias => alias.includes(query))
          || spec.desc.toLowerCase().includes(query))
        : BA_SLASH_SPECS;
      const tip = t('提示：输入 / 可唤起命令补全菜单，↑↓ 选择、Tab 补全、Enter 执行，Esc 关闭菜单。');
      if (!matched.length) return `${t('没有找到匹配')}「${filter}」${t('的命令')}\n\n${tip}`;
      const groups = [];
      for (const spec of matched) {
        let group = groups.find(item => item.title === spec.group);
        if (!group) { group = { title: spec.group, items: [] }; groups.push(group); }
        group.items.push(spec);
      }
      const body = groups.map(group => {
        const lines = group.items.map(spec => {
          const usage = `/${spec.name}${spec.args ? ` ${spec.args}` : ''}`;
          const aliasText = spec.aliases.length ? `（${spec.aliases.map(a => `/${a}`).join(' ')}）` : '';
          return `- \`${usage}\` ${aliasText}：${t(spec.desc)}`;
        });
        return `**${t(group.title)}**\n${lines.join('\n')}`;
      }).join('\n\n');
      return `${t('可用命令')}（${matched.length}）：\n\n${body}\n\n${tip}`;
    },

    async listLocalSessions({ includeArchived = false } = {}) {
      const rows = await this.localApi('/api/sessions');
      return (Array.isArray(rows) ? rows : [])
        .filter(item => includeArchived || item.status !== 'archived')
        .sort((a, b) => String(b.updated_at || '').localeCompare(String(a.updated_at || '')));
    },

    findLocalSession(sessions, query) {
      const q = String(query || '').trim().toLowerCase();
      if (!q) return { matches: [] };
      const exact = sessions.filter(item => String(item.id).toLowerCase() === q);
      if (exact.length) return { matches: exact };
      if (/^\d+$/.test(q)) {
        const index = Number(q) - 1;
        if (index >= 0 && index < sessions.length) return { matches: [sessions[index]] };
      }
      const prefix = sessions.filter(item => String(item.id).toLowerCase().startsWith(q));
      if (prefix.length) return { matches: prefix };
      return { matches: sessions.filter(item => String(item.title || '').toLowerCase().includes(q)) };
    },

    async switchLocalThread(id) {
      await this.loadLocalThread(id);
      this.loadHistory();
    },

    async openLocalSessionPicker() {
      if (typeof Dialog === 'undefined') return;
      const sessions = await this.listLocalSessions();
      const escape = Dom.escapeHtml;
      const currentId = this.localDaemonSessionId();
      const rowsHtml = sessions.length ? sessions.map(item => {
        const active = String(item.id) === String(currentId);
        const when = item.updated_at ? new Date(item.updated_at).toLocaleString() : '';
        return `<button type="button" class="blora-button" data-variant="${active ? 'secondary' : 'outline'}" data-session-pick="${escape(item.id)}" style="display:flex;flex-direction:column;align-items:flex-start;gap:4px;height:auto;padding:10px 12px;text-align:left;width:100%;">
          <span><strong>${escape(item.title || t('未命名会话'))}</strong> <small style="opacity:.65">${escape(String(item.id).slice(0, 16))}</small>${active ? ` · ${t('当前会话')}` : ''}</span>
          <small style="opacity:.65">${escape(item.workspace_path || '')}${when ? ` · ${escape(when)}` : ''}</small>
        </button>`;
      }).join('') : `<p>${t('暂无会话')}</p>`;
      const modal = Dialog.showModal({
        title: t('切换会话'),
        width: 640,
        content: `<div class="ba-connect-center" style="max-height:62dvh">${rowsHtml}</div>`,
        footer: `<button type="button" class="blora-button" data-variant="outline" data-session-close>${t('关闭')}</button>`,
      });
      const element = modal.element;
      element.querySelector('[data-session-close]')?.addEventListener('click', () => element.close('close'));
      element.addEventListener('click', async (event) => {
        const button = event.target.closest?.('[data-session-pick]');
        if (!button) return;
        const id = button.dataset.sessionPick;
        element.close('pick');
        try { await this.switchLocalThread(id); } catch (error) { this.appendError(error.message || String(error)); }
      });
    },

    async copyTextToClipboard(text) {
      try {
        if (navigator.clipboard?.writeText) {
          await navigator.clipboard.writeText(text);
          return true;
        }
      } catch (_) {}
      try {
        const area = document.createElement('textarea');
        area.value = text;
        area.setAttribute('readonly', '');
        area.style.position = 'fixed';
        area.style.opacity = '0';
        document.body?.appendChild(area);
        area.select?.();
        const ok = Boolean(document.execCommand?.('copy'));
        area.remove?.();
        if (ok) return true;
      } catch (_) {}
      return false;
    },

    _hideSlashMenu() {
      if (this._slashMenuEl) this._slashMenuEl.hidden = true;
      this._slashMatches = [];
    },

    _ensureSlashMenu() {
      if (this._slashMenuEl?.isConnected) return this._slashMenuEl;
      if (!document.body?.appendChild) return null;
      const menu = document.createElement('div');
      menu.className = 'ba-slash-menu';
      menu.setAttribute('role', 'listbox');
      menu.setAttribute('aria-label', t('斜杠命令'));
      menu.hidden = true;
      Object.assign(menu.style, {
        position: 'fixed',
        zIndex: '100000',
        maxHeight: '288px',
        overflowY: 'auto',
        padding: '6px',
        borderRadius: '12px',
        border: '1px solid var(--blora-color-border, rgba(127,127,127,.25))',
        background: 'var(--blora-color-bg-elevated, var(--popover, var(--blora-color-surface, #fff)))',
        color: 'var(--blora-color-text, var(--foreground, #1c1c1e))',
        boxShadow: '0 12px 32px rgba(0, 0, 0, 0.18)',
      });
      menu.addEventListener('mousedown', event => event.preventDefault());
      menu.addEventListener('click', (event) => {
        const row = event.target.closest?.('[data-slash-index]');
        if (!row) return;
        const spec = this._slashMatches?.[Number(row.dataset.slashIndex)];
        if (!spec) return;
        const input = document.getElementById('baInput');
        if (!input) return;
        this._pickSlashCompletion(spec, input);
      });
      document.body.appendChild(menu);
      this._slashMenuEl = menu;
      return menu;
    },

    _pickSlashCompletion(spec, input) {
      if (spec.needsArg) {
        input.value = `/${spec.name} `;
        input.style.height = 'auto';
        if (input.scrollHeight) input.style.height = `${input.scrollHeight + 2}px`;
        this._slashDismissedFor = input.value;
        this._hideSlashMenu();
        this.syncComposerState();
        input.focus?.();
        return;
      }
      input.value = '';
      input.style.height = '';
      this._slashDismissedFor = '';
      this._hideSlashMenu();
      this.syncComposerState();
      this.runLocalCommand(`/${spec.name}`).catch(error => this.appendError(error?.message || String(error)));
    },

    syncSlashMenu() {
      const input = document.getElementById('baInput');
      const value = input?.value || '';
      if (!input || this.mode !== 'chat' || value === this._slashDismissedFor) {
        this._hideSlashMenu();
        return;
      }
      const matches = matchBaSlash(value);
      if (!matches.length) { this._hideSlashMenu(); return; }
      this._slashMatches = matches;
      if (this._slashQuery !== value) {
        this._slashQuery = value;
        this._slashIndex = 0;
      }
      if (this._slashIndex < 0 || this._slashIndex >= matches.length) this._slashIndex = 0;
      const menu = this._ensureSlashMenu();
      if (!menu) return;
      const escape = Dom.escapeHtml;
      const active = this._slashIndex || 0;
      menu.innerHTML = matches.map((spec, index) => {
        const selected = index === active;
        return `<div role="option" data-slash-index="${index}" aria-selected="${selected}" style="padding:7px 10px;border-radius:8px;cursor:pointer;display:flex;align-items:baseline;justify-content:space-between;gap:12px;${selected ? 'background:color-mix(in srgb, var(--blora-color-primary, #5b5bd6) 15%, transparent);' : ''}">
          <span style="white-space:nowrap"><strong style="font-family:ui-monospace,SFMono-Regular,monospace">/${escape(spec.name)}</strong>${spec.args ? ` <small style="opacity:.55">${escape(spec.args)}</small>` : ''}</span>
          <span style="font-size:12px;opacity:.72;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${escape(t(spec.desc))}</span>
        </div>`;
      }).join('');
      menu.querySelectorAll('[data-slash-index]').forEach((row, index) => {
        row.addEventListener('mouseenter', () => {
          if (this._slashIndex === index) return;
          this._slashIndex = index;
          this.syncSlashMenu();
        });
      });
      const rect = input.getBoundingClientRect?.() || { left: 0, top: 600, width: 420 };
      const viewportH = window.innerHeight || 800;
      const viewportW = window.innerWidth || 1200;
      menu.style.bottom = `${Math.max(8, viewportH - rect.top + 6)}px`;
      menu.style.left = `${Math.max(8, Math.min(rect.left, viewportW - 360))}px`;
      menu.style.width = `${Math.min(Math.max(rect.width || 420, 340), viewportW - 16)}px`;
      menu.hidden = false;
    },

    handleSlashMenuKey(event) {
      const key = event.key;
      if (!['ArrowDown', 'ArrowUp', 'Tab', 'Enter', 'Escape'].includes(key)) return false;
      if (key === 'Enter' && (event.shiftKey || event.isComposing)) return false;
      const input = document.getElementById('baInput');
      if (!input) return false;
      if (input.value !== this._slashDismissedFor) this.syncSlashMenu();
      const menu = this._slashMenuEl;
      if (!menu || menu.hidden) return false;
      const list = this._slashMatches || [];
      if (!list.length) return false;
      if (key === 'ArrowDown') {
        this._slashIndex = ((this._slashIndex || 0) + 1) % list.length;
        this.syncSlashMenu();
        return true;
      }
      if (key === 'ArrowUp') {
        this._slashIndex = ((this._slashIndex || 0) - 1 + list.length) % list.length;
        this.syncSlashMenu();
        return true;
      }
      if (key === 'Escape') {
        this._slashDismissedFor = input.value;
        this._hideSlashMenu();
        return true;
      }
      if (key === 'Tab') {
        const spec = list[this._slashIndex || 0];
        input.value = `/${spec.name}${spec.args ? ' ' : ''}`;
        this._slashDismissedFor = input.value;
        this._hideSlashMenu();
        this.syncComposerState();
        return true;
      }
      this._pickSlashCompletion(list[this._slashIndex || 0], input);
      return true;
    },

    async runLocalCommand(text) {
      const [rawCommand, ...rest] = text.slice(1).trim().split(/\s+/);
      const typed = (rawCommand || '').toLowerCase();
      const arg = rest.join(' ').trim();
      const spec = BA_SLASH_BY_TOKEN.get(typed) || null;
      const command = spec ? spec.name : typed;
      const reply = (content) => {
        this.messages.push({ role: 'system', content });
        this.renderThread();
      };
      const sessionId = this.localDaemonSessionId();
      const threadId = this.localThreadId || sessionId;
      const requireSession = () => {
        if (!sessionId) throw new Error(t('请先创建或打开本机会话'));
        return sessionId;
      };
      const boolArg = (fallback) => {
        const key = arg.trim().toLowerCase();
        if (!key) return fallback;
        if (['on', 'true', '1', 'yes'].includes(key)) return true;
        if (['off', 'false', '0', 'no'].includes(key)) return false;
        return null;
      };
      const fmtNum = value => Number(value || 0).toLocaleString('en-US');
      const memoryLines = items => items.map(item => `- **${item.key}**：${item.value}`).join('\n');

      try {
        if (command === 'help') return reply(this.formatSlashHelp(arg));
        if (command === 'connect') {
          await this.openConnectCenter(arg.toLowerCase());
          return;
        }
        if (command === 'settings' || command === 'channels') {
          await window.BloraSettings?.open(command === 'channels' ? 'channels' : (arg.trim().toLowerCase() || 'channels'));
          return;
        }
        if (command === 'status') {
          const connector = this.connectorById(this.connectorId);
          return reply([
            `**${t('当前状态')}**`,
            `- ${t('连接器')}：${connector ? `${connector.name}${connector.online ? `（${t('在线')}）` : `（${t('离线')}）`}` : t('未选择')}`,
            `- ${t('模型')}：${this.modelDisplayName(this.selectedModel()) || '-'}`,
            `- ${t('运行模式')}：${this.agentMode || 'code'}`,
            `- ${t('运行权限')}：${this.selectedPermission()}`,
            `- ${t('运行状态')}：${this.streaming ? t('运行中') : t('空闲')}`,
            `- ${t('本机会话')}：${sessionId || '-'}`,
          ].join('\n'));
        }
        if (command === 'cancel') {
          if (!this.currentRequestId && !this.streaming) return reply(t('当前没有运行中的任务'));
          await this.stopCurrentRun();
          return reply(t('已请求取消当前运行'));
        }
        if (command === 'id') return reply(sessionId ? `${t('会话 ID')}：\`${sessionId}\`` : t('尚未打开会话，发送首条消息后自动创建'));
        if (command === 'copy') {
          const last = [...(this.messages || [])].reverse().find(item => item?.role === 'assistant' && item.content);
          if (!last) return reply(t('当前还没有助手回复可复制'));
          const copied = await this.copyTextToClipboard(String(last.content));
          if (copied) return reply(t('已复制最后一条助手回复'));
          if (typeof Dialog !== 'undefined') {
            Dialog.showModal({
              title: t('复制回复'),
              width: 640,
              content: `<textarea class="blora-textarea" rows="10" readonly style="width:100%">${Dom.escapeHtml(last.content)}</textarea>`,
            });
            return reply(t('当前浏览器不允许自动写入剪贴板，请在弹窗中手动复制'));
          }
          return reply(t('复制失败，当前环境不支持剪贴板写入'));
        }

        const streamingSafe = ['context', 'usage', 'approvals', 'git', 'diff', 'log', 'tasks', 'skills', 'plugins', 'mcp'];
        if (this.streaming && !streamingSafe.includes(command)) {
          return reply(t('当前有运行中的任务，请先 /cancel'));
        }

        switch (command) {
          case 'new':
            this.startNew();
            return;
          case 'model': {
            if (!arg) {
              await this.loadModels();
              if (this.modelsForMode().length) await this.openModelLibrary();
              return reply(`${t('当前模型')}：${this.modelDisplayName(this.selectedModel()) || '-'}`);
            }
            const query = arg.toLowerCase();
            const model = this.models.find(item => String(item.id).toLowerCase() === query
              || String(item.name || '').toLowerCase() === query
              || String(item.name || '').toLowerCase().includes(query)
              || String(item.model_id || '').toLowerCase() === query);
            if (!model) return reply(`${t('没有找到模型')}：${arg}`);
            this.setModel(model.id);
            return reply(`${t('已切换模型')}：${model.name || model.id}`);
          }
          case 'permission':
            if (!arg) return reply(`${t('当前运行权限')}：${this.selectedPermission()}\n${t('可用值')}：auto, acceptEdits, default, plan, bypassPermissions`);
            return reply(await this.applyLocalPermissionCommand(arg));
          case 'plan': {
            const enabled = boolArg(true);
            if (enabled === null) return reply('用法：/plan [on|off]');
            return reply(await this.applyLocalPermissionCommand(enabled ? 'plan' : 'auto'));
          }
          case 'yes': {
            const enabled = boolArg(true);
            if (enabled === null) return reply('用法：/yes [on|off]');
            return reply(await this.applyLocalPermissionCommand(enabled ? 'bypassPermissions' : 'auto'));
          }
          case 'no':
          case 'auto':
            return reply(await this.applyLocalPermissionCommand('auto'));
          case 'mode':
          case 'code':
          case 'work':
          case 'agent':
          case 'group': {
            const target = command === 'mode' ? arg.trim().toLowerCase() : command;
            if (!target) return reply(`${t('当前运行模式')}：${this.agentMode || 'code'}（可用值：code, work, agent, group）`);
            if (target === 'group') {
              if (window.BloraGroup && typeof window.BloraGroup.open === 'function') {
                await this.selectAgentMode('group');
                return reply('已切换到 Group 群聊模式。');
              }
              return reply(t('Group 群聊页面不可用（需要新版前端资源）。'));
            }
            if (!['code', 'work', 'agent'].includes(target)) return reply(t('运行模式无效，可选值：code, work, agent, group'));
            await this.selectAgentMode(target);
            if (command !== 'mode') {
              await this.startNew();
              return reply(`${t('已新开会话，运行模式')}：${target}`);
            }
            return reply(`${t('已切换运行模式')}：${this.agentMode}`);
          }
          case 'pwd': {
            let path = this.localSession?.workspace || '';
            if (!path && sessionId) {
              const ctx = await this.localApi(`/api/sessions/${encodeURIComponent(sessionId)}/context`).catch(() => null);
              path = ctx?.workspace_path || '';
            }
            if (!path && this.selectedWorkspaceId) {
              path = (this.workspaces || []).find(item => item.id === this.selectedWorkspaceId)?.path || '';
            }
            return reply(path ? `${t('工作区路径')}：\`${path}\`` : t('尚未选择工作区'));
          }
          case 'context': {
            const id = requireSession();
            const ctx = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/context`);
            const modelText = this.modelDisplayName([ctx.provider, ctx.model].filter(Boolean).join('::')) || this.modelDisplayName(this.selectedModel()) || '-';
            return reply([
              `**${t('会话上下文')}**`,
              `- ${t('会话 ID')}：\`${ctx.session_id || id}\``,
              `- ${t('工作区')}：\`${ctx.workspace_path || '-'}\``,
              `- ${t('模型')}：${modelText}`,
              `- ${t('运行权限')}：${ctx.permission_mode || '-'}`,
              `- ${t('输入 Tokens')}：${fmtNum(ctx.input_tokens)} · ${t('输出 Tokens')}：${fmtNum(ctx.output_tokens)}`,
              `- ${t('事件序号')}：${fmtNum(ctx.last_sequence)}`,
            ].join('\n'));
          }
          case 'compact': {
            const id = requireSession();
            const result = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/compact`, { method: 'POST' });
            await this.switchLocalThread(threadId);
            const summary = String(result?.summary || '').trim();
            return reply(`${t('会话历史已压缩')}${summary ? `\n\n\`\`\`\n${summary.slice(0, 3000)}\n\`\`\`` : ''}`);
          }
          case 'checkpoint': {
            const id = requireSession();
            await this.localApi(`/api/sessions/${encodeURIComponent(id)}/checkpoint`, { method: 'POST', body: { note: arg || 'manual' } });
            return reply(`${t('检查点已写入')}${arg ? `：${arg}` : ''}`);
          }
          case 'usage': {
            const query = sessionId ? `?session=${encodeURIComponent(sessionId)}` : '';
            const usage = await this.localApi(`/api/usage${query}`);
            const total = Number(usage.input_tokens || 0) + Number(usage.output_tokens || 0);
            return reply([
              `**${t('Token 用量')}**${sessionId ? `（${sessionId}）` : ''}`,
              `- ${t('输入')}：${fmtNum(usage.input_tokens)}`,
              `- ${t('输出')}：${fmtNum(usage.output_tokens)}`,
              `- ${t('缓存命中')}：${fmtNum(usage.cached_tokens)}`,
              `- ${t('合计输入+输出')}：${fmtNum(total)}`,
            ].join('\n'));
          }
          case 'tasks': {
            const query = sessionId ? `?session=${encodeURIComponent(sessionId)}` : '';
            const tasks = await this.localApi(`/api/tasks${query}`);
            if (!Array.isArray(tasks) || !tasks.length) return reply(t('当前没有后台任务'));
            return reply(`**${t('后台任务')}**\n${tasks.map(item =>
              `- \`${item.id}\` **${item.title}** · ${item.status}${item.cron ? ` · cron: ${item.cron}` : ''}`
            ).join('\n')}`);
          }
          case 'approvals': {
            const query = sessionId ? `?session=${encodeURIComponent(sessionId)}` : '';
            const approvals = await this.localApi(`/api/approvals${query}`);
            if (!Array.isArray(approvals) || !approvals.length) return reply(t('当前没有待审批请求'));
            return reply(`**${t('待审批请求')}**\n${approvals.map(item =>
              `- \`${item.id}\` ${item.summary || item.capability || ''}（${item.status || 'pending'}）`
            ).join('\n')}\n\n${t('也可直接在对话中的审批卡片里点允许或拒绝。')}`);
          }
          case 'sessions':
            await this.openLocalSessionPicker();
            return;
          case 'goto': {
            if (!arg) { await this.openLocalSessionPicker(); return; }
            const sessions = await this.listLocalSessions({ includeArchived: true });
            const { matches } = this.findLocalSession(sessions, arg);
            if (!matches.length) return reply(`${t('没有找到会话')}：${arg}`);
            if (matches.length > 1) {
              return reply(`${t('匹配到多个会话，请输入更精确的标题或序号')}：\n${matches.slice(0, 10).map(item => {
                const index = sessions.indexOf(item) + 1;
                return `- ${index}. ${item.title || t('未命名会话')}（\`${item.id}\`）`;
              }).join('\n')}`);
            }
            const target = matches[0];
            if (target.status === 'archived') await this.localApi(`/api/sessions/${encodeURIComponent(target.id)}/resume`, { method: 'POST' });
            await this.switchLocalThread(target.id);
            return reply(`${t('已切换到会话')}：${target.title || target.id}`);
          }
          case 'next':
          case 'prev': {
            const sessions = await this.listLocalSessions();
            if (sessions.length < 2) return reply(t('当前没有可切换的其他会话'));
            const index = sessions.findIndex(item => String(item.id) === String(sessionId || this.activeId));
            const step = command === 'next' ? 1 : -1;
            const nextIndex = ((index < 0 ? 0 : index + step) % sessions.length + sessions.length) % sessions.length;
            const target = sessions[nextIndex];
            await this.switchLocalThread(target.id);
            return reply(`${t('已切换到会话')}：${target.title || target.id}`);
          }
          case 'fork': {
            const id = requireSession();
            const created = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/fork`, { method: 'POST' });
            if (!created?.id) throw new Error(t('分叉响应缺少会话 ID'));
            await this.switchLocalThread(created.id);
            return reply(`${t('已分叉到新会话')}：\`${created.id}\``);
          }
          case 'archive': {
            const id = requireSession();
            await this.localApi(`/api/sessions/${encodeURIComponent(id)}/archive`, { method: 'POST' });
            await this.startNew();
            await this.loadHistory();
            return reply(`${t('已归档会话')} \`${id}\`，${t('输入')} \`/resume ${id}\` ${t('可恢复并重新打开')}`);
          }
          case 'resume': {
            if (!arg) return reply('用法：/resume <ID或标题>');
            const sessions = await this.listLocalSessions({ includeArchived: true });
            const { matches } = this.findLocalSession(sessions, arg);
            if (!matches.length) return reply(`${t('没有找到会话')}：${arg}`);
            const target = matches[0];
            if (target.status === 'archived') await this.localApi(`/api/sessions/${encodeURIComponent(target.id)}/resume`, { method: 'POST' });
            await this.switchLocalThread(target.id);
            return reply(`${t('已恢复并打开会话')}：${target.title || target.id}`);
          }
          case 'reload':
            await Promise.allSettled([this.loadModels(), this.loadConnectors(true), this.loadHistory()]);
            return reply(t('已刷新会话、模型与连接器列表'));
          case 'export': {
            const id = requireSession();
            const data = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/export`);
            const filename = `blora-session-${String(id).replace(/[^a-zA-Z0-9_-]/g, '')}.json`;
            const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' });
            const url = URL.createObjectURL(blob);
            const link = document.createElement('a');
            link.href = url;
            link.download = filename;
            document.body?.appendChild(link);
            link.click?.();
            link.remove?.();
            setTimeout(() => URL.revokeObjectURL?.(url), 1000);
            return reply(`${t('已导出会话 JSON')}：\`${filename}\``);
          }
          case 'memory': {
            const id = requireSession();
            const data = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/memory`);
            const memories = Array.isArray(data?.memories) ? data.memories : [];
            if (arg) {
              const found = memories.filter(item => item.key === arg || String(item.key).includes(arg));
              if (!found.length) return reply(`${t('没有找到记忆键')}：${arg}`);
              return reply(`**${t('记忆')}**\n${memoryLines(found)}`);
            }
            if (!memories.length) return reply(t('当前工作区还没有保存记忆'));
            return reply(`**${t('工作区记忆')}**（${memories.length}）\n${memoryLines(memories.slice(0, 50))}`);
          }
          case 'remember': {
            const id = requireSession();
            const sep = arg.indexOf('=') >= 0 ? '=' : ' ';
            const splitAt = arg.indexOf(sep);
            if (splitAt <= 0) return reply('用法：/remember <键>=<内容>（例如 /remember 偏好=回复用中文）');
            const key = arg.slice(0, splitAt).trim();
            const value = arg.slice(splitAt + 1).trim();
            if (!key || !value) return reply('用法：/remember <键>=<内容>');
            await this.localApi(`/api/sessions/${encodeURIComponent(id)}/memory`, { method: 'POST', body: { action: 'remember', key, value } });
            return reply(`${t('已记住')} **${key}**`);
          }
          case 'recall': {
            const id = requireSession();
            if (!arg) return reply('用法：/recall <关键词>');
            const data = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/memory`);
            const q = arg.toLowerCase();
            const found = (data?.memories || []).filter(item =>
              String(item.key || '').toLowerCase().includes(q) || String(item.value || '').toLowerCase().includes(q));
            if (!found.length) return reply(`${t('没有匹配的记忆')}：${arg}`);
            return reply(`**${t('匹配的记忆')}**\n${memoryLines(found.slice(0, 30))}`);
          }
          case 'forget': {
            const id = requireSession();
            if (!arg) return reply('用法：/forget <键>');
            await this.localApi(`/api/sessions/${encodeURIComponent(id)}/memory`, { method: 'POST', body: { action: 'forget', key: arg } });
            return reply(`${t('已删除记忆')}：${arg}`);
          }
          case 'skills':
          case 'plugins':
          case 'mcp': {
            const id = requireSession();
            const ext = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/extensions`);
            if (command === 'skills') {
              const skills = ext?.skills || [];
              return reply(skills.length ? `**${t('工作区技能')}**\n${skills.map(s => `- \`${s}\``).join('\n')}` : t('当前工作区 .blora/skills 下没有技能文件'));
            }
            if (command === 'plugins') {
              const plugins = ext?.plugins || [];
              return reply(plugins.length ? `**${t('插件')}**\n${plugins.map(item => `- **${item.name}**${item.description ? `：${item.description}` : ''}`).join('\n')}` : t('当前没有安装插件'));
            }
            const servers = ext?.mcp_servers || [];
            return reply(servers.length ? `**MCP ${t('服务器')}**\n${servers.map(item =>
              `- **${item.name}**：${item.connected ? t('已连接') : t('未连接')} · ${item.transport || '-'} · ${t('工具')} ${item.tool_count ?? 0}${item.enabled === false ? ` · ${t('已禁用')}` : ''}${item.error ? `\n  - ${item.error}` : ''}`
            ).join('\n')}` : t('当前未配置 MCP 服务器'));
          }
          case 'git': {
            const id = requireSession();
            const st = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/git/status`);
            return reply([
              `**Git Status**（\`${st.branch || '-'}\`）`,
              `- ${t('改动')}：+${Number(st.added || 0)} / -${Number(st.removed || 0)}`,
              `- ${t('领先/落后')}：↑${Number(st.ahead || 0)} ↓${Number(st.behind || 0)} · stash ${Number(st.stashes || 0)}`,
              `- ${st.clean ? t('工作区干净，无未提交改动') : t('工作区有未提交改动，输入 /diff 或 /files 查看')}`,
            ].join('\n'));
          }
          case 'diff': {
            const id = requireSession();
            const data = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/git/diff`);
            const textDiff = String(data?.diff || '').trim();
            if (!textDiff) return reply(t('当前工作区没有 diff'));
            const truncated = textDiff.length > 12000;
            return reply(`\`\`\`diff\n${truncated ? textDiff.slice(0, 12000) : textDiff}\n\`\`\`${truncated ? `\n\n${t('（diff 过长已截断，完整内容可运行 git diff 查看）')}` : ''}`);
          }
          case 'log': {
            const id = requireSession();
            const data = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/git/log`);
            const rawLog = String(data?.log || '').trim();
            return reply(rawLog ? `**Git Log**\n\`\`\`\n${rawLog.slice(0, 6000)}\n\`\`\`` : t('没有提交记录'));
          }
          case 'files': {
            const id = requireSession();
            const data = await this.localApi(`/api/sessions/${encodeURIComponent(id)}/git/files`);
            const files = Array.isArray(data?.files) ? data.files : [];
            if (!files.length) return reply(t('当前没有变更文件'));
            return reply(`**${t('变更文件')}**（${files.length}）\n${files.slice(0, 80).map(item => {
              const file = typeof item === 'string' ? { path: item } : item;
              return `- \`${file.status || ''}\` ${file.path || file.file || ''}`;
            }).join('\n')}`);
          }
          default:
            return reply(`${t('未识别的命令')}：/${typed}。${t('输入 /help 查看可用命令，或在输入框输入 / 选择。')}`);
        }
      } catch (error) {
        return reply(`**${t('命令执行失败')}**：${error?.message || String(error)}`);
      }
    },

    async ensureLocalThread(title) {
      if (this.localThreadId) return this.localThreadId;
      const version = this.localContextVersion;
      const connector = this.connectorById(this.connectorId);
      if (!connector || !connector.online) throw new Error(t('所选连接器当前离线'));
      const body = { title: String(title || t('本机会话')).trim().slice(0, 80) || t('本机会话') };
      if (this.selectedWorkspaceId) body.workspaceId = this.selectedWorkspaceId;
      if (this.agentMode) body.mode = this.agentMode;
      const response = await fetch(`/api/connectors/${encodeURIComponent(connector.id)}/sessions`, {
        method: 'POST', credentials: 'same-origin',
        headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
        body: JSON.stringify(body),
      });
      const data = await response.json().catch(() => ({}));
      if (version !== this.localContextVersion) throw new DOMException('Session changed', 'AbortError');
      if (!response.ok) throw new Error(data.error || t('创建本机会话失败'));
      this.localThreadId = data.id;
      this.localSession = { threadId: data.id, daemonSessionId: data.daemonSessionId, workspaceId: data.workspaceId };
      this.activeId = data.id;
      if (data.agentMode) this.agentMode = data.agentMode;
      if (data.workspaceId) this.selectedWorkspaceId = data.workspaceId;
      this.renderAgentMode();
      this.renderWorkspaceSelection();
      this.syncRightPanel();
      return data.id;
    },

    buildChatPromptAndImages(text, attachments = []) {
      const items = Array.isArray(attachments) ? attachments : [];
      const imageUrls = [];
      const notes = [];
      for (const item of items) {
        if (item.kind === 'image' && item.dataUrl) {
          imageUrls.push(item.dataUrl);
        } else if (item.textContent) {
          notes.push(`<attachment name="${item.filename || 'file'}"${item.truncated ? ' truncated="true"' : ''}>\n${item.textContent}\n</attachment>`);
        } else if (item.filename) {
          notes.push(`[${t('附件')}: ${item.filename} (${this.formatBytes(item.bytes || 0)})]`);
        }
      }
      const combinedText = [text, ...notes].filter(Boolean).join('\n\n');
      return { combinedText, imageUrls };
    },

    async uploadLocalAttachment(threadId, item) {
      if (item?.id && item?.path && item?.sha256) return item;
      const dataUrl = String(item.dataUrl || '');
      const comma = dataUrl.indexOf(',');
      let data = comma >= 0 ? dataUrl.slice(comma + 1) : '';
      let mime = String(item.mime || '');
      const match = dataUrl.match(/^data:([^;,]+)?(?:;base64)?,/i);
      if (match?.[1]) mime = match[1];
      if (!data && item.file && typeof item.file.arrayBuffer === 'function') {
        const bytes = new Uint8Array(await item.file.arrayBuffer());
        let binary = '';
        const chunk = 0x8000;
        for (let offset = 0; offset < bytes.length; offset += chunk) {
          binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk));
        }
        data = btoa(binary);
      }
      const response = await fetch(`/api/sessions/${encodeURIComponent(threadId)}/attachments`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
        body: JSON.stringify({
          kind: item.kind === 'image' ? 'image' : 'file',
          mime: mime || 'application/octet-stream',
          name: item.filename || item.name || 'attachment',
          data,
        }),
      });
      const result = await response.json().catch(() => ({}));
      if (!response.ok) throw new Error(result.error || t('附件上传失败'));
      return result;
    },

    async queueLocalInput(text, input) {
      const localText = text;
      if (input) { input.value = ''; input.style.height = ''; this.syncComposerState(); }
      const node = { role: 'user', content: localText, _queued: true, _new: true };
      this.messages.push(node);
      // daemon 投递时会回显 user.input，先登记去重。
      this.pendingUserEchoes.push(localText);
      this.renderThread();
      try {
        const queuedAttachments = (this.draftAttachments || []).slice();
        const uploaded = [];
        for (const item of queuedAttachments) {
          uploaded.push(await this.uploadLocalAttachment(this.localThreadId, item));
        }
        const response = await fetch(`/api/connectors/threads/${this.localThreadId}/inputs`, {
          method: 'POST',
          credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify({ text: localText, mode: 'steer', attachments: uploaded })
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('排队失败'));
        if (queuedAttachments.length) {
          this.draftAttachments = [];
          this.renderAttachments();
        }
      } catch (error) {
        const index = this.messages.indexOf(node);
        if (index >= 0) this.messages.splice(index, 1);
        this.pendingUserEchoes = this.pendingUserEchoes.filter(item => item !== localText);
        this.renderThread();
        this.appendError(error.message || t('排队失败'));
        if (input) { input.value = localText; this.syncComposerState(); }
      }
    },

    async sendLocal(rawText, attachments = []) {
      if (this.streaming || this.pendingApproval || (this.localInterrupted && !this.localReviewReady)) {
        if (this.localInterrupted && !this.localReviewReady) this.appendError(t('请先完成中断运行的人工核查'));
        return;
      }
      if (this.localInterrupted && this.localReviewReady && !this.localReplacementRequestId) {
        this.appendError(t('缺少已确认的替换请求 ID，请重新完成人工核查'));
        return;
      }
      const connector = this.connectorById(this.connectorId);
      if (!connector || !connector.online) return this.appendError(t('所选连接器当前离线'));
      const input = document.getElementById('baInput');
      if (input) { input.value = ''; input.style.height = ''; this.syncComposerState(); }
      const { combinedText } = this.buildChatPromptAndImages(rawText, attachments);
      const text = combinedText || rawText || t('（已附加资料）');
      const displayAttachments = (attachments || []).map(item => ({
        id: String(item.id ?? ''),
        kind: item.kind,
        filename: item.filename || item.name || '',
        mime: item.mime,
        byte_size: Number(item.bytes ?? item.byte_size ?? 0),
      }));
      const uiHeader = window.BloraUI?.UI_CONTEXT_HEADER || '';
      const displayRaw = uiHeader && rawText.includes(uiHeader)
        ? rawText.slice(0, rawText.indexOf(uiHeader))
        : rawText;
      this.messages.push({
        role: 'user',
        content: displayRaw || t('（已附加资料）'),
        ...(displayAttachments.length ? { attachments: displayAttachments } : {}),
        _new: true
      });
      // daemon 会把同一条提示再回显一次（user.input），先登记以便去重。
      this.pendingUserEchoes.push(text);
      const assistant = { role: 'assistant', content: '', _new: true };
      this.messages.push(assistant);
      this.localAssistant = '';
      this.localReasoning = '';
      this.renderThread();
      this.setStreaming(true);
      const version = this.localContextVersion;
      try {
        const threadId = await this.ensureLocalThread(rawText || displayAttachments[0]?.filename || t('新对话'));
        if (this.localThreadId === threadId) this.saveRecapChoice();
        if (version !== this.localContextVersion) return;
        if (this.localPermission === 'bypassPermissions' && this.confirmedBypassFor !== threadId) {
          const confirmed = typeof Dialog !== 'undefined'
            ? await Dialog.confirm(t('开启全部允许'), t('开启后将跳过所有审批，包括有风险的操作。确认仅在当前会话有效。'), {
              danger: true, confirmText: t('开启全部允许'),
            })
            : false;
          if (!confirmed) {
            this.syncLocalPermission('auto');
            this.confirmedBypassFor = null;
            throw new Error(t('已取消开启全部允许'));
          }
          this.confirmedBypassFor = threadId;
          const persisted = await this.persistLocalPermission('bypassPermissions');
          if (!persisted) {
            this.syncLocalPermission('auto');
            this.confirmedBypassFor = null;
            throw new Error(t('设置运行权限失败'));
          }
        }
        if (threadId && !this.localSession) {
          this.localSession = { threadId, daemonSessionId: threadId, workspaceId: this.selectedWorkspaceId || null };
          this.syncRightPanel();
        }
        const uploadedAttachments = [];
        for (const item of attachments || []) {
          uploadedAttachments.push(await this.uploadLocalAttachment(threadId, item));
        }
        if (uploadedAttachments.length) {
          const byDraft = new Map((attachments || []).map((item, index) => [String(item.id ?? ''), uploadedAttachments[index]]));
          this.messages.forEach(message => {
            if (!Array.isArray(message.attachments)) return;
            message.attachments = message.attachments.map(att => {
              const uploaded = byDraft.get(String(att.id ?? ''));
              return uploaded ? { ...att, id: uploaded.id, ...uploaded } : att;
            });
          });
        }
        const recovering = !!(this.localInterrupted && this.localReviewReady);
        const requestId = recovering ? this.localReplacementRequestId : `req_${crypto.randomUUID()}`;
        if (!requestId) throw new Error(t('缺少已确认的替换请求 ID，请重新完成人工核查'));
        this.currentRequestId = requestId;
        this.localRequestId = requestId;
        this.crRunRequestId = requestId;
        if (!this._seenUserRequestIds) this._seenUserRequestIds = new Set();
        this._seenUserRequestIds.add(requestId);
        const { response, data } = await this.startLocalRunWithRecovery(threadId, requestId, text, uploadedAttachments);
        if (version !== this.localContextVersion) return;
        if (!response.ok) {
          if (data?.cancelled) {
            if (this.messages[this.messages.length - 1]?.role === 'assistant') this.messages.pop();
            if (this.messages[this.messages.length - 1]?.role === 'user') this.messages.pop();
            this.pendingUserEchoes.pop();
            if (input) { input.value = text; this.syncComposerState(); }
            this.renderThread();
            this.setStreaming(false);
            return;
          }
          throw new Error(data.error || t('启动本机运行失败'));
        }
        this.currentRunId = data.runId || null;
        this.localStopped = data.status === 'running';
        if (recovering && requestId === this.localReplacementRequestId) this.clearLocalRecovery();
        this.renderConnectorStatus();
        this.renderThread();
        await this.connectLocalEvents(threadId, requestId);
      } catch (error) {
        if (version !== this.localContextVersion || error.name === 'AbortError') return;
        const last = this.messages[this.messages.length - 1];
        if (last?.role === 'assistant' && !last.content) this.messages.pop();
        this.appendError(error.message || t('本机运行失败'));
        this.setStreaming(false);
        if (this.activeId && !(this.localInterrupted && this.localReviewReady)) {
          await this.loadLocalThread(this.activeId);
        }
      }
    },

    stopLocalEvents() {
      this.localEventAbort?.abort();
      this.localEventAbort = null;
      this.stopLocalTranscriptSync();
      if (this.localReconnectTimer) {
        clearTimeout(this.localReconnectTimer);
        this.localReconnectTimer = null;
      }
    },

    stopLocalTranscriptSync() {
      if (this.localTranscriptTimer) {
        clearInterval(this.localTranscriptTimer);
        this.localTranscriptTimer = null;
      }
    },

    startLocalTranscriptSync(threadId, requestId) {
      this.stopLocalTranscriptSync();
      this.localDeltaSuppressed = false;
      this.localSawSse = false;
      this.localLastSseAt = 0;
      this.localTranscriptStartedAt = Date.now();
      this.localTranscriptTimer = setInterval(() => {
        // While SSE is actively delivering events the polling fallback adds no
        // information; only poll after a quiet period so a dropped stream is
        // still reconciled without fetching the full transcript every tick.
        if (this.localSawSse && Date.now() - (this.localLastSseAt || 0) < 4000) return;
        this.syncLocalTranscript(threadId, requestId).catch(() => {});
      }, 1500);
      this.localTranscriptTimer.unref?.();
    },

    // SSE can be buffered or dropped by an intermediary. Poll the persisted
    // thread while a local run is active so the reply still appears and the
    // streaming state ends even if no event frames reach the browser.
    async syncLocalTranscript(threadId, requestId) {
      if (this.localThreadId !== threadId) {
        this.stopLocalTranscriptSync();
        return;
      }
      const response = await fetch(`/api/connectors/threads/${threadId}`, { credentials: 'same-origin' });
      if (!response.ok) return;
      const data = await response.json();
      if (this.localThreadId !== threadId) return;
      const latest = data.latestRun;
      if (!latest || latest.request_id !== requestId) {
        this.stopLocalTranscriptSync();
        return;
      }
      const terminal = ['succeeded', 'failed', 'cancelled', 'interrupted'].includes(latest.status);
      const sseRecent = this.localSawSse && Date.now() - (this.localLastSseAt || 0) < 5000;
      const missedRecap = terminal && data.messages?.some(row => row.role === 'recap'
        && !this.messages.some(m => m.role === 'recap' && Number(m.connector_sequence) === Number(row.connector_sequence)));
      if (sseRecent && !missedRecap) {
        // SSE is delivering events (or delivered very recently). Never let the
        // polling fallback overwrite partial streamed text. Only close the UI
        // if the persisted run is terminal but its terminal frame was lost.
        if (terminal) {
          this.applyLocalRecovery({
            latestRun: latest,
            recovery: data.recovery,
            interruptedRequestId: latest.status === 'interrupted' ? (latest.request_id || data.recovery?.requestId || null) : null,
            replacementRequestId: data.recovery?.confirmedReplacementRequestId || latest.recovery_replacement_request_id || null,
            pendingReplacementRequestId: data.recovery?.pendingReplacementRequestId || null,
            reviewedAt: data.recovery?.reviewedAt || latest.reviewed_at || null,
            reviewReady: !!(data.recovery?.confirmedReplacementRequestId || latest.reviewed_at),
          });
          this.localStopped = false;
          this.setStreaming(false);
          this.localApprovals = [];
          this.localInputs = [];
          this.finishRecap();
          this.stopLocalEvents();
          this.renderThread();
          this.renderConnectorStatus();
        }
        return;
      }
      if (!missedRecap && !this.localSawSse && Date.now() - (this.localTranscriptStartedAt || 0) < 3000) return;
      const messages = Array.isArray(data.messages) ? data.messages : [];
      if (messages.length) {
        // The persisted transcript includes tool calls and reasoning, so the
        // fallback shows the same timeline the SSE path would have produced.
        this.messages = messages.map(message => ({ ...message }));
        this._resetThreadWindow();
        const lastAssistant = [...messages].reverse()
          .find(message => message.role === 'assistant' && message.content);
        this.localAssistant = lastAssistant?.content || '';
        this.localDeltaSuppressed = true;
        this.renderThread();
      }
      if (Number.isSafeInteger(data.connectorSequence) && data.connectorSequence > this.localSequence) {
        this.localSequence = data.connectorSequence;
      }
      if (latest.status === 'running') this.refreshLocalPending().catch(() => {});
      if (terminal) {
        this.applyLocalRecovery({
          latestRun: latest,
          recovery: data.recovery,
          interruptedRequestId: latest.status === 'interrupted' ? (latest.request_id || data.recovery?.requestId || null) : null,
          replacementRequestId: data.recovery?.confirmedReplacementRequestId || latest.recovery_replacement_request_id || null,
          pendingReplacementRequestId: data.recovery?.pendingReplacementRequestId || null,
          reviewedAt: data.recovery?.reviewedAt || latest.reviewed_at || null,
          reviewReady: !!(data.recovery?.confirmedReplacementRequestId || latest.reviewed_at),
        });
        this.localStopped = false;
        this.setStreaming(false);
        this.localApprovals = [];
        this.localInputs = [];
        this.finishRecap();
        this.stopLocalEvents();
        this.renderThread();
        this.renderConnectorStatus();
      }
    },

    hasDuplicateRecentAssistant(text) {
      const norm = String(text || '').trim();
      if (!norm) return false;
      for (let i = this.messages.length - 1; i >= 0; i -= 1) {
        const msg = this.messages[i];
        if (msg?.role === 'user') break;
        if (msg?.role === 'assistant' && !msg.tool_calls && (msg.content || '').trim() === norm) return true;
      }
      return false;
    },

    async stopCurrentRun() {
      if (this.runLocation !== 'local') {
        this.abort?.abort();
        this.setStreaming(false);
        return;
      }
      const requestId = this.currentRequestId || this.localRequestId || this.crRunRequestId;
      if (!this.localThreadId || !requestId) {
        this.setStreaming(false);
        return;
      }
      const button = document.getElementById('baStop');
      if (button) button.disabled = true;
      try {
        const response = await fetch(`/api/connectors/threads/${this.localThreadId}/runs/${encodeURIComponent(requestId)}/cancel`, {
          method: 'POST', credentials: 'same-origin', headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }), body: '{}',
        });
        const data = await response.json().catch(() => ({}));
        if (response.status === 409) {
          this.localStopped = true;
          this.setStreaming(false);
          this.renderThread();
          return;
        }
        if (!response.ok) throw new Error(data.error || t('取消运行失败'));
        // Wait for the connector's terminal status event before closing the
        // event stream. Closing immediately can race the status relay.
        this.localStopped = true;
        this.setStreaming(false);
        this.renderThread();
      } catch (error) {
        this.appendError(error.message || t('取消运行失败'));
      } finally {
        if (button) button.disabled = false;
      }
    },

    async verifyLocalRun(threadId, requestId) {
      try {
        const response = await fetch(`/api/connectors/threads/${threadId}/runs/${encodeURIComponent(requestId)}/status`, { credentials: 'same-origin' });
        if (!response.ok) return null;
        return await response.json();
      } catch (_) { return null; }
    },

    async startLocalRunWithRecovery(threadId, requestId, prompt, attachments = []) {
      const model = this._resolveSessionModelId();
      const permission = this.selectedPermission();
      const recap = this.connectorById(this.connectorId)?.supportsRecap ? this.recapOverride ?? undefined : undefined;
      const confirmed = permission === 'bypassPermissions' && this.confirmedBypassFor === threadId;
      const post = async () => {
        const response = await fetch(`/api/connectors/threads/${threadId}/runs`, {
          method: 'POST', credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify({ prompt, requestId, recap, ...(model ? { model } : {}), permission,
            ...(Array.isArray(attachments) && attachments.length ? { attachments } : {}),
            ...(confirmed ? { confirmed: true } : {}),
            }),
        });
        const data = await response.json().catch(() => ({}));
        return { response, data };
      };
      let outcome = await post();
      if (outcome.response.status >= 500) {
        const status = await this.verifyLocalRun(threadId, requestId);
        if (status?.status === 'running') return { response: { ok: true }, data: status };
        if (!status) outcome = await post();
      }
      return outcome;
    },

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
          const dataLine = part.split('\n').find(line => line.startsWith('data:'));
          if (!dataLine) continue;
          const dataText = dataLine.slice(dataLine.startsWith('data: ') ? 6 : 5);
          let event;
          try { event = JSON.parse(dataText); } catch (_) { continue; }
          if (!signal.aborted) onEvent(event);
        }
      }
    },

    async connectLocalEvents(threadId, requestId) {
      this.stopLocalEvents();
      const abort = new AbortController();
      this.localEventAbort = abort;
      this.currentRequestId = requestId;
      if (requestId) this.startLocalTranscriptSync(threadId, requestId);
      try {
        const response = await fetch(`/api/connectors/threads/${threadId}/events?after=${encodeURIComponent(this.localSequence || 0)}`, {
          credentials: 'same-origin', headers: { Accept: 'text/event-stream' }, signal: abort.signal,
        });
        if (!response.ok) {
          const data = await response.json().catch(() => ({}));
          throw new Error(data.error || t('事件流连接失败'));
        }
        await this.readLocalEvents(response, abort.signal, event => this.handleLocalEvent(event, requestId));
      } catch (error) {
        if (error.name !== 'AbortError') this.appendError(error.message || t('本地事件流中断'));
      } finally {
        if (this.localEventAbort === abort) this.localEventAbort = null;
        const latest = !abort.signal.aborted ? await this.syncLocalRun(threadId, requestId) : null;
        // A CR restart or proxy drop ends the stream while the daemon run keeps
        // going. Reconnect so tool calls, approvals and the terminal status are
        // resumed instead of leaving an empty reply behind.
        // Keep the session stream alive while the page is open. This is also
        // what makes a TUI-started run appear without a CR-owned request.
        if (!abort.signal.aborted && this.localThreadId === threadId
          && this.connectorById(this.connectorId)?.online) {
          if (this.localReconnectTimer) clearTimeout(this.localReconnectTimer);
          this.localReconnectTimer = setTimeout(() => {
            this.localReconnectTimer = null;
            if (this.localThreadId === threadId) {
              this.refreshLocalPending().catch(() => {});
              this.connectLocalEvents(threadId, requestId).catch(() => {});
            }
          }, 1500);
        }
      }
    },

    async syncLocalRun(threadId, requestId) {
      try {
        const response = await fetch(`/api/connectors/threads/${threadId}/runs/${encodeURIComponent(requestId)}/status`, { credentials: 'same-origin' });
        if (!response.ok) return null;
        const latest = await response.json();
        if (!latest || latest.requestId !== requestId) {
          if (this.localStopped) this.stopLocalEvents();
          return null;
        }
        this.currentRequestId = latest.requestId;
        this.currentRunId = latest.runId || this.currentRunId;
        if (latest.status === 'interrupted') {
          this.applyLocalRecovery({
            latestRun: {
              request_id: latest.requestId,
              run_id: latest.runId,
              status: latest.status,
              reviewed_at: latest.reviewedAt,
              recovery_replacement_request_id: latest.recoveryReplacementRequestId,
            },
            interruptedRequestId: requestId,
            replacementRequestId: latest.recoveryReplacementRequestId || null,
            pendingReplacementRequestId: latest.recoveryPendingReplacementRequestId || null,
            reviewedAt: latest.reviewedAt || null,
            reviewReady: !!latest.reviewedAt,
            recoveryGuidance: latest.recoveryGuidance || null,
          });
          this.localStopped = false;
        } else if (['succeeded', 'failed', 'cancelled'].includes(latest.status)) {
          if (this.localInterrupted === requestId) this.clearLocalRecovery();
          this.localStopped = false;
        }
        if (['succeeded', 'failed', 'cancelled'].includes(latest.status)) {
          this.localStopped = false;
          this.setStreaming(false);
          this.localApprovals = [];
          this.localInputs = [];
          this.finishRecap();
          this.stopLocalEvents();
        }
        this.renderConnectorStatus();
        this.renderThread();
        return latest;
      } catch (_) {
        return null;
      }
    },

    handleLocalEvent(event, requestId) {
      const kind = event.kind || (typeof event.event === 'string' ? event.event : event.event?.type);
      if (event.kind) {
        this.localSawSse = true;
        this.localLastSseAt = Date.now();
      }
      const sequence = Number(event.sequence || event.event?.sequence || 0);
      if (sequence > this.localSequence) this.localSequence = sequence;
      if (kind === 'run.status' && event.status === 'interrupted') {
        const activeRequestId = event.requestId || this.currentRequestId || requestId;
        if (!activeRequestId || activeRequestId === (this.currentRequestId || requestId)) {
          const currentInterrupted = this.localInterrupted;
          if (currentInterrupted === activeRequestId) {
            // A replayed interruption for the current request must not wipe a
            // confirmation the user already recorded.
          } else if (!currentInterrupted || this.localReviewReady) {
            this.localInterrupted = activeRequestId;
            this.localReviewReady = false;
            this.localReplacementRequestId = null;
            this.localRecoveryPendingReplacementRequestId = null;
            this.localRecoveryReviewedAt = null;
            this.localRecoveryGuidance = null;
          }
          this.localStopped = false;
          this.setStreaming(false);
          this.localApprovals = [];
          this.localInputs = [];
          this.localRecap = null;
          this.renderConnectorStatus();
          this.renderThread();
        }
        return;
      }
      if (kind === 'run.recovery.acknowledged') {
        if (event.sessionId && this.localThreadId && event.sessionId !== this.localThreadId) return;
        if (!event.replacementRequestId) return;
        if (this.localInterrupted && event.recoveryRequestId
            && this.localInterrupted !== event.recoveryRequestId
            && this.localInterrupted !== event.replacementRequestId) return;
        this.localInterrupted = event.recoveryRequestId || this.localInterrupted;
        this.localReplacementRequestId = event.replacementRequestId;
        this.localRecoveryPendingReplacementRequestId = event.replacementRequestId;
        this.localReviewReady = true;
        if (!this.localRecoveryReviewedAt) this.localRecoveryReviewedAt = new Date().toISOString();
        this.renderConnectorStatus();
        this.renderThread();
        return;
      }
      const activeRequestId = this.currentRequestId || requestId;
      if (this.localInterrupted && this.localReviewReady && event.requestId
          && event.requestId !== this.localReplacementRequestId
          && event.requestId !== this.localInterrupted) {
        return;
      }
      const sameRun = !!event.runId && !!this.currentRunId && event.runId === this.currentRunId;
      const runMismatch = !!event.runId && !!this.currentRunId && !sameRun;
      const requestMismatch = !!event.requestId && !!activeRequestId
        && event.requestId !== activeRequestId && !sameRun;
      if (runMismatch || requestMismatch) {
        // A run started from the local TUI may appear while CR is idle. Adopt
        // it instead of dropping every event for a different run id.
        if (this.streaming) return;
        this.currentRequestId = event.requestId || null;
        this.currentRunId = event.runId || null;
        this.crRunRequestId = null;
        this.localAssistant = '';
        this.localReasoning = '';
      }
      // Approval events carry the run id but not the request id; fill it in
      // when the same run's stream starts.
      if (event.requestId && (!this.currentRequestId || sameRun)) this.currentRequestId = event.requestId;
      if (event.runId) this.currentRunId = event.runId;
      if (kind === 'permission.changed') {
        const select = document.getElementById('baPermission');
        if (select && event.permissionMode) {
          const permission = this._permissionAlias(event.permissionMode);
          this.syncLocalPermission(permission);
          if (permission !== 'bypassPermissions' || this.confirmedBypassFor !== this.localThreadId) {
            this.confirmedBypassFor = null;
          }
        }
        return;
      }
      if (kind === 'approval.resolved') {
        const card = typeof CSS !== 'undefined'
          ? document.querySelector(`[data-approval-card="${CSS.escape(event.approvalId)}"]`)
          : null;
        this.localApprovals = this.localApprovals.filter(item => item.approvalId !== event.approvalId);
        if (card && card.classList) {
          card.classList.add('cr-fade-out');
          setTimeout(() => { card.remove(); this.renderThread(); }, 120);
        } else {
          this.renderThread();
        }
        return;
      }
      if (kind === 'input.resolved') {
        const card = typeof CSS !== 'undefined'
          ? document.querySelector(`[data-input-card="${CSS.escape(event.inputRequestId)}"]`)
          : null;
        this.localInputs = this.localInputs.filter(item => item.inputRequestId !== event.inputRequestId);
        if (card && card.classList) {
          card.classList.add('cr-fade-out');
          setTimeout(() => { card.remove(); this.renderThread(); }, 120);
        } else {
          this.renderThread();
        }
        return;
      }
      if (kind === 'approval.requested') {
          // Pending events can arrive before the first run.status frame (or for
          // a TUI-origin run with no CR ledger row). Only reject an event when
          // we already know a different run is active.
          if (this.currentRunId && event.runId && event.runId !== this.currentRunId) return;
          if (!this.currentRunId && event.runId) this.currentRunId = event.runId;
        if (!this.localApprovals.some(item => item.approvalId === event.approvalId)) {
          this.localApprovals.push(event);
          this._newApprovals.add(event.approvalId);
        }
        if (!this.streaming) { this.localStopped = true; this.setStreaming(true); }
        this.renderThread();
        return;
      }
      if (kind === 'input.requested') {
          // See approval.requested above: accept pending questions when the
          // active run id is not known yet.
          if (this.currentRunId && event.runId && event.runId !== this.currentRunId) return;
          if (!this.currentRunId && event.runId) this.currentRunId = event.runId;
        if (!this.localInputs.some(item => item.inputRequestId === event.inputRequestId)) {
          this.localInputs.push(event);
          this._newInputs.add(event.inputRequestId);
        }
        if (!this.streaming) { this.localStopped = true; this.setStreaming(true); }
        this.renderThread();
        return;
      }
      // Canonical events have a sequence and replay on reconnect; the hub also sends
      // unsequenced control copies for older clients. Only consume the former.
      if (kind === 'run.event' && event.event?.type?.startsWith('recap.')) {
        const { type, payload = {} } = event.event;
        if (type === 'recap.started') {
          this.localRecap = { status: 'reviewing', cycle: payload.cycle, runId: event.runId };
          if (!this.streaming) this.setStreaming(true);
        } else if (['recap.feedback', 'recap.failed', 'recap.completed'].includes(type)) {
          if (this.messages.some(m => m.role === 'recap' && Number(m.connector_sequence) === sequence)) return;
          const status = type === 'recap.feedback' ? 'incomplete' : type === 'recap.failed' ? 'failed' : payload.status;
          const meta = { ...payload, status, runId: event.runId, neededFromUser: payload.needed_from_user };
          this.messages.push({ role: 'recap', content: payload.summary || '', tool_calls: meta, connector_sequence: sequence, _new: true });
          this.localRecap = status === 'paused' ? meta : null;
          this.localAssistant = '';
          this.localReasoning = '';
        }
        this.renderThread();
        return;
      }
      if (kind === 'run.status') {
        if (event.status === 'running') {
          this.localRecap = null;
          this.currentRunId = event.runId || this.currentRunId;
          this.localStopped = true;
          this.setStreaming(true);
          const confirmedReplacement = this.localInterrupted && this.localReviewReady
            ? this.localReplacementRequestId
            : null;
          if (confirmedReplacement && event.requestId === confirmedReplacement) {
            this.clearLocalRecovery();
          }
          // Reconciliation after a reconnect restored a run and backfilled
          // missed events; reload instead of leaving the stale transcript.
          if (event.recovered && this.localThreadId) {
            this.loadLocalThread(this.localThreadId).catch(() => {});
          } else {
            this.renderConnectorStatus();
            this.renderThread();
          }
          return;
        }
        if (['succeeded', 'failed', 'cancelled'].includes(event.status)) {
          const owned = !!event.requestId && event.requestId === this.crRunRequestId;
          this.localStopped = false;
          this.setStreaming(false);
          // TUI-origin runs share the session-level SSE stream; never close it
          // on their terminal status or later runs would stop appearing.
          if (owned) this.stopLocalEvents();
          else this.crRunRequestId = null;
          this.localApprovals = [];
          this.localInputs = [];
          this.finishRecap();
          this.localAssistant = '';
          this.localReasoning = '';
          if (event.recovered && this.localThreadId) {
            this.loadLocalThread(this.localThreadId).catch(() => {});
            return;
          }
          this.renderThread();
        }
        return;
      }
      if (kind === 'run.event') {
        if (!this.streaming) { this.localStopped = true; this.setStreaming(true); }
        const canonical = event.event || {};
        if (canonical.type === 'user.input' && typeof canonical.payload?.text === 'string') {
          const text = canonical.payload.text;
          const reqId = event.requestId || activeRequestId;
          // CR 已经乐观地把这条提示推给用户了；daemon 回显时不要再插一条，
          // 否则同一条消息会在会话里出现两次。
          const echoIndex = this.pendingUserEchoes.indexOf(text);
          if (echoIndex >= 0) {
            this.pendingUserEchoes.splice(echoIndex, 1);
            if (reqId) {
              if (!this._seenUserRequestIds) this._seenUserRequestIds = new Set();
              this._seenUserRequestIds.add(reqId);
            }
            // 排队消息投递成功：去掉乐观气泡上的「已排队」标记。
            const queued = [...this.messages].reverse().find(item => item._queued && item.content === text);
            if (queued) { queued._queued = false; this.renderThread(); }
            return;
          }
          if (reqId) {
            if (!this._seenUserRequestIds) this._seenUserRequestIds = new Set();
            if (this._seenUserRequestIds.has(reqId)) return;
            this._seenUserRequestIds.add(reqId);
          }
          const last = this.messages[this.messages.length - 1];
          if (!(last?.role === 'user' && last.content === text)) this.messages.push({ role: 'user', content: text, _new: true });
          this.renderThread();
        } else if (canonical.type === 'assistant.delta' && typeof canonical.payload?.text === 'string') {
          if (this.localDeltaSuppressed) return;
          // A new answer segment starts a new thinking segment; never carry the
          // previous reasoning text into the next one.
          this.localReasoning = '';
          this.localAssistant += canonical.payload.text;
          const last = this.messages[this.messages.length - 1];
          if (last?.role === 'assistant' && !last.tool_calls) last.content = this.localAssistant;
          else this.messages.push({ role: 'assistant', content: this.localAssistant, _new: true });
          this.renderThread();
        } else if (canonical.type === 'assistant.message.completed' && typeof canonical.payload?.text === 'string') {
          this.localDeltaSuppressed = false;
          this.localReasoning = '';
          this.localAssistant = canonical.payload.text;
          const last = this.messages[this.messages.length - 1];
          if (last?.role === 'assistant') last.content = this.localAssistant;
          else if (!this.hasDuplicateRecentAssistant(this.localAssistant)) {
            this.messages.push({ role: 'assistant', content: this.localAssistant, _new: true });
          }
          this.renderThread();
        } else if (canonical.type === 'assistant.reasoning' && typeof canonical.payload?.text === 'string') {
          const text = canonical.payload.text;
          this.localAssistant = '';
          const last = this.messages[this.messages.length - 1];
          if (last?.role === 'reasoning') {
            this.localReasoning += text;
            last.content = this.localReasoning;
          } else {
            this.localReasoning = text;
            const reasoning = { role: 'reasoning', content: this.localReasoning, _new: true };
            // The composer creates an empty assistant bubble before events
            // arrive; thinking belongs before that bubble, not after it.
            if (last?.role === 'assistant' && !last.content && !last.tool_calls) {
              this.messages.splice(this.messages.length - 1, 0, reasoning);
            } else {
              this.messages.push(reasoning);
            }
          }
          this.renderThread();
        } else if (canonical.type === 'plan.updated') {
          const payload = canonical.payload || {};
          this.localPlan = {
            steps: Array.isArray(payload.steps) ? payload.steps : [],
            note: typeof payload.note === 'string' ? payload.note : null,
          };
          this.renderLocalPlan();
        } else if (canonical.type === 'tool.requested') {
          const payload = canonical.payload || {};
          this.localAssistant = '';
          this.localReasoning = '';
          const callId = payload.call_id || null;
          const existing = callId
            ? this.messages.find(message => message.role === 'tool'
              && message.tool_call_id === callId && message.tool_calls?.status === 'running')
            : null;
          if (existing) {
            // Retried model turns can repeat the request for the same call.
            existing.tool_name = payload.tool || existing.tool_name;
            existing.tool_calls = { arguments: payload.arguments ?? null, status: 'running' };
            existing.content = '';
          } else {
            const toolMessage = {
              role: 'tool',
              tool_name: payload.tool || 'tool',
              tool_call_id: callId,
              tool_calls: { arguments: payload.arguments ?? null, status: 'running' },
              content: '',
              _new: true,
            };
            // Same as reasoning: keep the empty assistant placeholder after
            // the activity row instead of above it.
            const last = this.messages[this.messages.length - 1];
            if (last?.role === 'assistant' && !last.content && !last.tool_calls) {
              this.messages.splice(this.messages.length - 1, 0, toolMessage);
            } else {
              this.messages.push(toolMessage);
            }
          }
          this.renderThread();
        } else if (canonical.type === 'tool.output' && typeof canonical.payload?.text === 'string') {
          const message = this.findLocalTool(canonical.payload);
          if (message) {
            message.content = (message.content || '') + canonical.payload.text;
            this.renderThread();
          }
        } else if (canonical.type === 'tool.completed' || canonical.type === 'tool.failed') {
          const payload = canonical.payload || {};
          const message = this.findLocalTool(payload);
          if (message) {
            const meta = message.tool_calls && typeof message.tool_calls === 'object'
              ? message.tool_calls
              : {};
            meta.status = canonical.type === 'tool.completed'
              ? (payload.ok === false ? 'failed' : 'succeeded')
              : 'failed';
            if (canonical.type === 'tool.failed' && typeof payload.error === 'string') {
              meta.error = payload.error;
            }
            message.tool_calls = meta;
            if (meta.status === 'failed') this.offerErrorShare(message);
            else this.renderThread();
          }
        }
      }
    },

    updateStreamingBubble(row, message, live) {
      const body = row.querySelector('.ba-markdown');
      const thought = row.querySelector('.ba-thinking-detail pre');
      if (!body) return false;
      const content = String(message.content || '');
      const reasoning = message.reasoning ? String(message.reasoning) : '';
      if (reasoning && !thought) return false;
      if (thought) thought.textContent = reasoning;
      if (watchLayout && page.streaming && !watchMarkdownNeedsPreview(content)) {
        body.classList.add('ba-markdown--streaming');
        const previous = body.textContent;
        if (previous !== content) {
          body.textContent = content;
          body._renderedHtml = content;
        }
        return true;
      }
      if (content.includes('```' + (window.BloraUI?.FENCE_LANG || 'blora-ui'))) {
        body.classList.remove('ba-markdown--streaming');
        const rendered = this.assistantContentHtml(content, message, row._rowKey);
        if (body._renderedHtml !== rendered) {
          body._renderedHtml = rendered;
          body.innerHTML = rendered;
        }
        this.mountUiHosts(row);
        return true;
      }
      if (this.streaming && live) {
        body.classList.add('ba-markdown--streaming');
        const previous = body.textContent;
        if (previous !== content) {
          body.textContent = content;
          if (motion() && content.length <= 1800) revealText(body, { textContent: previous, _fadeTimes: body._fadeTimes });
        }
        return true;
      }
      body.classList.remove('ba-markdown--streaming');
      const rendered = this.renderRich(content);
      if (body._renderedHtml !== rendered) {
        const previous = { textContent: body.textContent, _fadeTimes: body._fadeTimes };
        body._renderedHtml = rendered;
        body.innerHTML = rendered;
        if (live && motion()) revealText(body, previous);
      }
      return true;
    },

    latestRecapRow() {
      for (let index = this.messages.length - 1; index >= 0; index -= 1) {
        const message = this.messages[index];
        if (message.role === 'recap') return message;
      }
      return null;
    },

    finishRecap() {
      const row = this.latestRecapRow();
      this.localRecap = row?.tool_calls?.status === 'paused'
        ? { ...row.tool_calls, summary: row.content } : null;
    },

    async refreshLocalPending() {
      if (!this.localThreadId) return;
      if (this._pendingRefresh) return this._pendingRefresh;
      const connector = this.connectorById(this.connectorId);
      if (!connector?.online) return;
      this._pendingRefresh = (async () => {
        const threadId = this.localThreadId;
        try {
        // The connector returns the session's authoritative pending set. Do not
        // filter by the last known run id: a TUI-origin run has no CR ledger
        // row, and the previous run may already be terminal.
        const response = await fetch(`/api/connectors/threads/${threadId}/pending`, { credentials: 'same-origin' });
        if (!response.ok) return;
        const data = await response.json();
        if (this.localThreadId !== threadId) return;
        const previousApprovals = new Set(this.localApprovals.map(item => item.approvalId));
        const previousInputs = new Set(this.localInputs.map(item => item.inputRequestId));
        this.localApprovals = Array.isArray(data.approvals) ? data.approvals : [];
        this.localInputs = Array.isArray(data.inputs) ? data.inputs : [];
        if (this.localRecap?.status !== 'reviewing') this.localRecap = data.recap?.status === 'paused' ? data.recap : null;
        const pendingRunId = this.localRecap?.runId || this.localInputs[0]?.runId || this.localApprovals[0]?.runId;
        if (pendingRunId) this.currentRunId = pendingRunId;
        if (this.localApprovals.length || this.localInputs.length) {
          if (!this.streaming) { this.localStopped = true; this.setStreaming(true); }
        }
        for (const item of this.localApprovals) if (!previousApprovals.has(item.approvalId)) this._newApprovals.add(item.approvalId);
        for (const item of this.localInputs) if (!previousInputs.has(item.inputRequestId)) this._newInputs.add(item.inputRequestId);
        this.renderThread();
        } catch (_) {}
      })().finally(() => { this._pendingRefresh = null; });
      return this._pendingRefresh;
    },

    async decideLocalApproval(approvalId, runId, allow) {
      if (!this.localThreadId) return;
      try {
        const response = await fetch(`/api/connectors/threads/${this.localThreadId}/pending/${encodeURIComponent(approvalId)}/approval`, {
          method: 'POST', credentials: 'same-origin', headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }), body: JSON.stringify({ allow, runId }),
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('审批提交失败'));
        const card = document.querySelector(`[data-approval-card="${CSS.escape(approvalId)}"]`);
        await this.fadeRemove(card);
        this.localApprovals = this.localApprovals.filter(item => item.approvalId !== approvalId);
        this.renderThread();
      } catch (error) { this.appendError(error.message); }
    },

    async answerLocalInput(inputRequestId, runId) {
      if (!this.localThreadId) return;
      const item = this.localInputs.find(entry => entry.inputRequestId === inputRequestId);
      if (!item) return;
      const composed = this.composeLocalInputAnswer(item);
      if (composed.error) {
        if (typeof composed.index === 'number') this.setQuestionPage(inputRequestId, composed.index, true);
        this.appendError(composed.error);
        return;
      }
      const effectiveRunId = runId || item.runId;
      try {
        const response = await fetch(`/api/connectors/threads/${this.localThreadId}/pending/${encodeURIComponent(inputRequestId)}/input`, {
          method: 'POST', credentials: 'same-origin', headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify({ answer: composed.answer, ...(effectiveRunId ? { runId: effectiveRunId } : {}) }),
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('回答提交失败'));
        const card = document.querySelector(`[data-input-card="${CSS.escape(inputRequestId)}"]`);
        await this.fadeRemove(card);
        delete this.questionPages[inputRequestId];
        this.localInputs = this.localInputs.filter(item => item.inputRequestId !== inputRequestId);
        this.renderThread();
      } catch (error) { this.appendError(error.message); }
    },

    async reviewLocalRun(requestId = null) {
      const targetRequestId = requestId || this.localInterrupted;
      if (!this.localThreadId || !targetRequestId) {
        return this.appendError(t('当前没有可核查的中断运行'));
      }
      if (typeof Dialog === 'undefined') {
        return this.appendError(t('无法打开人工核查对话框'));
      }
      let recoveryData = null;
      try {
        const response = await fetch(
          `/api/connectors/threads/${encodeURIComponent(this.localThreadId)}/recovery?requestId=${encodeURIComponent(targetRequestId)}`,
          { credentials: 'same-origin' },
        );
        const data = await response.json().catch(() => ({}));
        if (!response.ok) throw new Error(data.error || t('读取恢复指引失败'));
        if (data.requestId && data.requestId !== targetRequestId) {
          throw new Error(t('中断请求已变化，请刷新会话后重试'));
        }
        recoveryData = data;
      } catch (error) {
        return this.appendError(error.message || t('读取恢复指引失败'));
      }
      const guidance = recoveryData.recoveryGuidance || this.localRecoveryGuidance || {};
      const checks = Array.isArray(guidance.checks) ? guidance.checks : [
        'canonical event history for the request/run',
        'tool request/output/completion details',
        'workspace changes and affected external systems',
      ];
      const outcome = String(guidance.outcome || 'unknown');
      const automaticReplay = guidance.automatic_replay === false ? 'false' : String(Boolean(guidance.automatic_replay));
      const nextStep = String(guidance.next_step || '');
      const tools = Array.isArray(guidance.recorded_tools) ? guidance.recorded_tools : [];
      const toolRows = tools.length
        ? `<div class="ba-recovery-tools"><strong>${t('已记录的工具证据')}</strong><ul>${tools.map(item => `<li><code>#${Dom.escapeHtml(item.sequence)}</code> ${Dom.escapeHtml(item.tool || t('未知工具'))} · ${Dom.escapeHtml(item.event || '')}<small>${Dom.escapeHtml(item.verification_focus || '')}</small></li>`).join('')}</ul></div>`
        : `<p class="ba-question__hint">${t('没有记录到可展示的工具证据，仍需检查工作区与外部系统。')}</p>`;
      const checksHtml = checks.map(item => `<li>${Dom.escapeHtml(item)}</li>`).join('');
      const content = `<div class="ba-recovery-review" data-recovery-review="${Dom.escapeHtml(targetRequestId)}">`
        + `<p class="ba-recovery-review__notice"><strong>${t('运行结果未知')}</strong> ${t('系统不会自动重放这次运行；确认会记录你的选择，并用于下一次发送。')}</p>`
        + `<div class="ba-recovery-review__meta"><span>${t('中断请求')}：<code>${Dom.escapeHtml(targetRequestId)}</code></span>`
        + (recoveryData.reviewedAt || this.localRecoveryReviewedAt ? `<span>${t('上次核查')}：${Dom.escapeHtml(recoveryData.reviewedAt || this.localRecoveryReviewedAt)}</span>` : '')
        + `</div>`
        + `<div class="ba-recovery-review__guidance"><span>${t('结果状态')}：<code>${Dom.escapeHtml(outcome)}</code></span><span>${t('自动重放')}：<code>${Dom.escapeHtml(automaticReplay)}</code></span>${nextStep ? `<p>${t('下一步')}：${Dom.escapeHtml(nextStep)}</p>` : ''}</div>`
        + `<div><strong>${t('需要核查的内容')}</strong><ul>${checksHtml}</ul></div>`
        + toolRows
        + `<div class="ba-recovery-review__checklist">`
        + `<label class="ba-choice"><input type="checkbox" data-recovery-check="historyReviewed"><span>${t('已检查规范事件历史')}</span></label>`
        + `<label class="ba-choice"><input type="checkbox" data-recovery-check="toolEvidenceReviewed"><span>${t('已检查工具请求、输出与完成证据')}</span></label>`
        + `<label class="ba-choice"><input type="checkbox" data-recovery-check="workspaceReviewed"><span>${t('已检查工作区变更')}</span></label>`
        + `<label class="ba-choice"><input type="checkbox" data-recovery-check="externalSystemsReviewed"><span>${t('已检查受影响的外部系统')}</span></label>`
        + `</div></div>`;
      const modal = Dialog.showModal({
        title: t('人工核查中断运行'),
        width: 640,
        content,
        footer: `<button type="button" class="blora-button" data-variant="outline" data-recovery-cancel>${t('取消')}</button>`
          + `<button type="button" class="blora-button" data-variant="primary" data-recovery-submit disabled>${t('记录核查声明')}</button>`,
      });
      const element = modal.element;
      const submit = element.querySelector('[data-recovery-submit]');
      const syncSubmit = () => {
        const flags = [...element.querySelectorAll('[data-recovery-check]')];
        if (submit) submit.disabled = !(flags.length && flags.every(input => input.checked));
      };
      element.querySelectorAll('[data-recovery-check]').forEach(input => input.addEventListener('change', syncSubmit));
      element.querySelector('[data-recovery-cancel]')?.addEventListener('click', () => modal.close(false));
      submit?.addEventListener('click', async () => {
        const flags = {};
        element.querySelectorAll('[data-recovery-check]').forEach(input => { flags[input.dataset.recoveryCheck] = input.checked; });
        if (!Object.values(flags).every(Boolean)) return;
        submit.disabled = true;
        try {
          const response = await fetch(`/api/connectors/threads/${encodeURIComponent(this.localThreadId)}/recovery`, {
            method: 'POST', credentials: 'same-origin',
            headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
            body: JSON.stringify({
              requestId: targetRequestId,
              ...(this.localReplacementRequestId ? { replacementRequestId: this.localReplacementRequestId } : {}),
              ...flags,
            }),
          });
          const data = await response.json().catch(() => ({}));
          if (!response.ok) throw new Error(data.error || t('记录人工核查失败'));
          const reviewedAt = data.reviewedAt || new Date().toISOString();
          this.applyLocalRecovery({
            latestRun: { request_id: targetRequestId, status: 'interrupted' },
            interruptedRequestId: targetRequestId,
            replacementRequestId: data.replacementRequestId || recoveryData.recoveryReplacementRequestId || this.localReplacementRequestId,
            pendingReplacementRequestId: data.replacementRequestId || recoveryData.recoveryPendingReplacementRequestId || null,
            reviewedAt,
            reviewReady: true,
            recoveryGuidance: data.recoveryGuidance || guidance,
          });
          modal.close(true);
          this.renderConnectorStatus();
          this.renderThread();
          window.app?.showToast?.(t('已记录，下一次发送会使用新的请求。'), 'success');
        } catch (error) {
          submit.disabled = false;
          element.querySelectorAll('[data-recovery-check]').forEach(input => { syncSubmit(); });
          this.appendError(error.message || t('记录人工核查失败'));
        }
      });
    },

    computeWorkStatusText() {
      if (this.localRecap?.status === 'reviewing') return t('正在复核结果...');
      const runningTool = [...this.messages].reverse().find(m => m.role === 'tool' && m.tool_calls?.status === 'running');
      if (runningTool) {
        const args = runningTool.tool_calls?.arguments || {};
        const cmd = args.command || args.cmd || args.CommandLine || args.script;
        if (typeof cmd === 'string' && cmd.trim()) {
          const singleLine = cmd.trim().replace(/\s+/g, ' ');
          return `${t('正在执行命令')}：${singleLine}`;
        }
        const name = runningTool.tool_name || 'tool';
        return `${t('正在执行')}：${name}`;
      }
      if (this.localAssistant) return t('正在回复...');
      if (this.localReasoning) return t('正在思考...');
      for (let i = this.messages.length - 1; i >= 0; i -= 1) {
        const m = this.messages[i];
        if (m.role === 'user') break;
        if (m.role === 'assistant' && m.content) return t('正在回复...');
        if (m.role === 'reasoning' || (m.role === 'assistant' && m.reasoning)) return t('正在思考...');
      }
      return t('正在思考...');
    },

    updateWorkStatus() {
      const host = document.getElementById('baWorkStatus');
      const textEl = document.getElementById('baWorkStatusText');
      if (!host) return;
      const active = Boolean(this.streaming);
      const hidden = String(!active);
      if (host.dataset.baHidden !== hidden) {
        host.dataset.baHidden = hidden;
        host.hidden = !active;
      }
      if (!active || !textEl) return;
      const text = this.computeWorkStatusText();
      if (textEl.textContent !== text) textEl.textContent = text;
    },

    setStreaming(active) {
      this.streaming = active;
      const send = document.getElementById('baSend');
      const stop = document.getElementById('baStop');
      if (send) send.hidden = active;
      if (stop) stop.hidden = !active;
      const star = document.getElementById('baStar');
      if (star) star.hidden = !active;
      this.syncComposerState();
      this.updateWorkStatus();
      if (this.activeId) {
        const activeKey = String(this.activeId);
        const row = [...document.querySelectorAll('#baHistoryList .chat-row')]
          .find(item => item.dataset.id === activeKey);
        if (row) {
          if (active) row.setAttribute('data-status', 'running');
          else row.removeAttribute('data-status');
        }
        const item = this._lastHistoryArgs?.items?.find(it => !it.unbound && String(it.id ?? '') === activeKey);
        if (item) item.running = Boolean(active);
      }
      this.mountBloraLoader(star, active);
    },

    appendError(message) {
      const thread = document.getElementById('baThread');
      const empty = thread?.querySelector('blora-empty');
      if (empty) empty.remove();
      const node = document.createElement('div');
      node.className = 'ba-bubble ba-bubble--assistant cr-fade-in';
      node.textContent = message;
      thread?.appendChild(node);
    },

    async sendChat(text, model, attachments = []) {
      const system = document.getElementById('baSystem')?.value || '';
      const temperature = Number(document.getElementById('baTemperature')?.value || 1);
      const maxTokens = Number(document.getElementById('baMaxTokens')?.value || 4096);
      const thinking = document.getElementById('baThinking')?.checked !== false;
      const reasoningEffort = document.getElementById('baReasoning')?.value || 'medium';
      const { combinedText, imageUrls } = this.buildChatPromptAndImages(text, attachments);
      const displayAttachments = (attachments || []).map(item => ({
        id: item.id,
        kind: item.kind,
        filename: item.filename,
        mime: item.mime,
        byte_size: item.bytes
      }));
      this.messages.push({
        role: 'user',
        content: text || t('（已附加资料）'),
        ...(displayAttachments.length ? { attachments: displayAttachments } : {}),
        _new: true
      });
      this.messages.push({ role: 'assistant', content: '', reasoning: '' });
      this.renderThread();
      this.setStreaming(true);
      this.abort = new AbortController();
      let full = '';
      let reasoning = '';
      let streamError = null;
      try {
        const apiMessages = [];
        if (system) apiMessages.push({ role: 'system', content: system });
        const history = this.messages.slice(0, -1);
        history.forEach((message, idx) => {
          if (message.role !== 'user' && message.role !== 'assistant') return;
          if (idx === history.length - 1 && message.role === 'user' && (imageUrls.length || combinedText !== (message.content || ''))) {
            if (imageUrls.length) {
              apiMessages.push({
                role: 'user',
                content: [
                  { type: 'text', text: combinedText || t('请查看图片') },
                  ...imageUrls.map(url => ({ type: 'image_url', image_url: { url } }))
                ]
              });
            } else {
              apiMessages.push({ role: 'user', content: combinedText });
            }
          } else {
            apiMessages.push({ role: message.role, content: message.content || '' });
          }
        });
        const response = await fetch('/api/playground/chat', {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            model,
            messages: apiMessages,
            temperature,
            max_tokens: maxTokens,
            stream: true,
            thinking,
            reasoning_effort: reasoningEffort
          }),
          signal: this.abort.signal
        });
        if (!response.ok) {
          const data = await response.json().catch(() => ({}));
          throw new Error(data.error || `${t('请求失败 (')}${response.status})`);
        }
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let buffer = '';
        while (true) {
          const chunk = await reader.read();
          if (chunk.done) break;
          buffer += decoder.decode(chunk.value, { stream: true });
          const lines = buffer.split('\n');
          buffer = lines.pop() || '';
          for (const line of lines) {
            if (!line.startsWith('data: ')) continue;
            const data = line.slice(6).trim();
            if (data === '[DONE]') continue;
            let parsed;
            try { parsed = JSON.parse(data); } catch (_) { continue; }
            if (parsed.error) {
              streamError = new Error(parsed.error.message || t('上游流式响应失败'));
              break;
            }
            const delta = parsed.choices?.[0]?.delta;
            if (delta?.reasoning_content) reasoning += delta.reasoning_content;
            if (delta?.content) full += delta.content;
            const last = this.messages[this.messages.length - 1];
            last.content = full;
            last.reasoning = reasoning;
            this.renderThread();
          }
        }
        await this.persistChat(model, system, temperature, maxTokens);
        if (streamError) throw streamError;
      } catch (err) {
        const last = this.messages[this.messages.length - 1];
        if (err.name === 'AbortError') {
          if (last && last.role === 'assistant' && !last.content && !last.reasoning) this.messages.pop();
        } else if (last && last.role === 'assistant' && !last.content && !last.reasoning) {
          last.content = err.message || t('请求失败');
        } else {
          this.messages.push({ role: 'assistant', content: err.message || t('请求失败') });
        }
        this.renderThread();
      } finally {
        this.setStreaming(false);
        this.abort = null;
        this.loadBalance();
      }
    },

    async persistChat(model, system, temperature, maxTokens) {
      const payload = this.messages.filter(message => message.role === 'user' || message.role === 'assistant').map(message => ({
        role: message.role,
        content: message.content || '',
        reasoning: message.reasoning || null
      }));
      const headers = await this.csrfHeaders({ 'Content-Type': 'application/json' });
      if (!this.activeId) {
        const created = await fetch('/api/conversations', {
          method: 'POST',
          credentials: 'same-origin',
          headers,
          body: JSON.stringify({
            title: (payload.find(message => message.role === 'user')?.content || t('新对话')).slice(0, 40),
            model,
            system_prompt: system,
            temperature,
            max_tokens: maxTokens,
            messages: payload
          })
        });
        const data = await created.json().catch(() => ({}));
        if (!created.ok || !data.id) throw new Error(data.error || t('保存对话失败'));
        this.activeId = data.id;
      } else {
        const saved = await fetch(`/api/conversations/${this.activeId}/messages`, {
          method: 'PUT',
          credentials: 'same-origin',
          headers,
          body: JSON.stringify({ messages: payload })
        });
        if (!saved.ok) {
          const data = await saved.json().catch(() => ({}));
          throw new Error(data.error || t('保存对话失败'));
        }
      }
      this.loadHistory();
    },

    async sendImage(text, model) {
      this.setStreaming(true);
      this.abort = new AbortController();
      try {
        const response = await fetch('/api/agent/images', {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            model,
            prompt: text,
            size: document.getElementById('baImageSize')?.value || '1024x1024'
          }),
          signal: this.abort.signal
        });
        const data = await response.json().catch(() => ({}));
        if (response.status === 404 && !data.error) return this.showUnavailable();
        if (!response.ok) throw new Error(data.error || `${t('生成失败 (')}${response.status})`);
        this.images.unshift(data);
        this.showImage(data.id);
      } catch (err) {
        if (err.name !== 'AbortError') this.appendError(err.message || t('生成失败'));
      } finally {
        this.setStreaming(false);
        this.abort = null;
        this.loadBalance();
      }
    },

    async sendManage(text, model, attachmentIds = []) {
      const attachments = (this.draftAttachments || []).map(item => ({
        id: item.id,
        kind: item.kind,
        filename: item.filename,
        mime: item.mime,
        byte_size: item.bytes,
        truncated: item.truncated === true,
        source: item.source || 'upload',
        url: item.url || null
      }));
      this.messages.push({
        role: 'user',
        content: text || t('（已附加资料）'),
        attachments
      });
      this.renderThread();
      await this.readManageStream('/api/agent/manage/runs', {
        thread_id: this.activeId,
        model,
        text,
        attachment_ids: attachmentIds
      });
    },

    async decide(approvalId, decision) {
      if (!approvalId || this.streaming) return;
      this.pendingApproval = null;
      const model = this.selectedModel();
      await this.readManageStream(`/api/agent/manage/approvals/${approvalId}`, { decision, model });
    },

    async readManageStream(url, body) {
      this.setStreaming(true);
      this.abort = new AbortController();
      let assistant = '';
      let failure = '';
      try {
        const response = await fetch(url, {
          method: 'POST',
          credentials: 'same-origin',
          headers: await this.csrfHeaders({ 'Content-Type': 'application/json' }),
          body: JSON.stringify(body),
          signal: this.abort.signal
        });
        if (response.status === 404) return this.showUnavailable();
        if (!response.ok) {
          const data = await response.json().catch(() => ({}));
          const error = new Error(data.error || `${t('请求失败 (')}${response.status})`);
          error.code = data.code;
          throw error;
        }
        const contentType = response.headers.get('content-type') || '';
        if (!contentType.includes('text/event-stream')) {
          const data = await response.json().catch(() => ({}));
          throw new Error(data.error || t('当前模式不可用'));
        }
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let buffer = '';
        while (true) {
          const chunk = await reader.read();
          if (chunk.done) break;
          buffer += decoder.decode(chunk.value, { stream: true });
          const parts = buffer.split('\n\n');
          buffer = parts.pop() || '';
          for (const part of parts) {
            const line = part.split('\n').find(item => item.startsWith('data: '));
            if (!line) continue;
            const event = JSON.parse(line.slice(6));
            if (event.type === 'run.started' && event.payload?.thread_id) this.activeId = event.payload.thread_id;
            if (event.type === 'assistant.delta') {
              assistant += event.payload?.text || '';
              this.upsertAssistant(assistant);
            }
            if (event.type === 'tool.requested') assistant = '';
            if (event.type === 'tool.completed') {
              this.messages.push({ role: 'tool', tool_name: event.payload.name, tool_call_id: event.payload.id, content: JSON.stringify(event.payload.output || {}, null, 2) });
              this.renderThread();
            }
            if (event.type === 'approval.required') {
              this.pendingApproval = event.payload;
              this.renderThread();
            }
            if (event.type === 'run.failed') failure = event.payload?.error || t('管理对话失败');
            if (event.type === 'run.completed') assistant = '';
          }
        }
      } catch (err) {
        if (err.name !== 'AbortError') {
          failure = err.code === 'stale_multiplier'
            ? t('倍率已变化，请重新生成草案')
            : (err.message || t('请求失败'));
        }
      } finally {
        this.setStreaming(false);
        this.abort = null;
        this.loadBalance();
        if (this.activeId) await this.loadThread(this.activeId);
        this.offerErrorShareForNewFailures();
        if (failure) this.appendError(failure);
      }
    },

    upsertAssistant(text) {
      const last = this.messages[this.messages.length - 1];
      if (!last || last.role !== 'assistant' || last.tool_calls) this.messages.push({ role: 'assistant', content: text });
      else last.content = text;
      this.renderThread();
    },

    showUnavailable() {
      const thread = document.getElementById('baThread');
      setHTML(thread, `<blora-empty title="${t('当前模式不可用')}" description="${t('这个实例没有开放对应接口。')}"></blora-empty>`);
    },

    toggleHistory(open) {
      document.getElementById('baHistory')?.classList.toggle('is-open', open);
      document.getElementById('baOverlay')?.classList.toggle('is-open', open);
    }
  };

  page.imSender = {
    parse: parseImSenderSegments,
    html: imSenderSegmentsHtml,
    colorSlot: imSenderColorSlot,
  };
  window.BloraAgentPage = page;
}());
