/* SPDX-License-Identifier: GPL-3.0-or-later */
/* TUI RightPanel parity: Info, Files+Editor, Terminal/Processes, Side Chat, Subagents */
(() => {
  'use strict';

  const PANEL_ID = 'right-panel';
  const RESIZER_ID = 'right-panel-resizer';
  const STORAGE_OPEN = 'blora-rp-open';
  const STORAGE_TAB = 'blora-rp-tab';
  const STORAGE_WIDTH = 'blora-rp-width';

  const state = {
    open: false,
    tab: 'info',
    width: 380,
    files: [],
    fileFilter: '',
    openDocs: [], // { path, content, savedContent, dirty }
    activeDocPath: null,
    findQuery: '',
    processes: [],
    selectedProcId: null,
    procOutput: '',
    sideSessionId: null,
    sideMessages: [],
    sideBusy: false,
    agentsFilter: 'all',
  };

  function qs(id) {
    return document.getElementById(id);
  }

  function currentSessionId() {
    return window.BloraWeb?.currentSessionId?.() || null;
  }

  async function apiJson(url, opts = {}) {
    const res = await fetch(url, {
      headers: { 'content-type': 'application/json', ...(opts.headers || {}) },
      ...opts,
    });
    if (!res.ok) {
      const msg = await res.text().catch(() => res.statusText);
      throw new Error(msg || `HTTP ${res.status}`);
    }
    const ct = res.headers.get('content-type') || '';
    return ct.includes('application/json') ? res.json() : res.text();
  }

  function setOpen(nextOpen) {
    const panel = qs(PANEL_ID);
    const resizer = qs(RESIZER_ID);
    const toggle = qs('toggle-right-panel');
    if (!panel) return;
    state.open = Boolean(nextOpen);
    panel.hidden = !state.open;
    if (resizer) resizer.hidden = !state.open;
    if (toggle) toggle.setAttribute('aria-expanded', state.open ? 'true' : 'false');
    if (state.open) {
      panel.style.width = `${state.width}px`;
      window.BloraLiquid?.initDropletTracks(panel);
      window.BloraLiquid?.updateLens(panel);
      refreshActiveTab();
    }
    try {
      localStorage.setItem(STORAGE_OPEN, state.open ? '1' : '0');
    } catch {}
  }

  function switchTab(tabName) {
    state.tab = tabName;
    try {
      localStorage.setItem(STORAGE_TAB, tabName);
    } catch {}
    const track = qs('rp-tabs');
    if (track) {
      track.querySelectorAll('.ba-droplet-tab').forEach((btn) => {
        const active = btn.dataset.rpTab === tabName;
        btn.setAttribute('aria-selected', active ? 'true' : 'false');
        if (active) window.BloraLiquid?.updateDroplet(track, btn);
      });
    }
    ['info', 'files', 'terminal', 'chat', 'agents'].forEach((name) => {
      const pane = qs(`rp-pane-${name}`);
      if (pane) pane.hidden = name !== tabName;
    });
    if (state.open) refreshActiveTab();
  }

  function refreshActiveTab() {
    if (state.tab === 'info') renderInfo();
    else if (state.tab === 'files') loadFiles();
    else if (state.tab === 'terminal') loadProcesses();
    else if (state.tab === 'chat') renderSideChat();
    else if (state.tab === 'agents') loadAgents();
  }

  /* ---------- 1. Info Tab ---------- */
  async function renderInfo() {
    const pane = qs('rp-pane-info');
    if (!pane) return;
    const sid = currentSessionId();
    const titleEl = qs('session-title');
    const pathEl = qs('session-path');
    const usageEl = qs('session-usage');
    const modelBtn = qs('composer-meta-model');
    const permBtn = qs('composer-meta-perm');

    let contextInfo = null;
    if (sid) {
      try {
        contextInfo = await apiJson(`/api/sessions/${encodeURIComponent(sid)}/context`);
      } catch {}
    }

    pane.innerHTML = '';
    const card = document.createElement('div');
    card.className = 'ba-dialog__card';
    card.style.display = 'grid';
    card.style.gap = '10px';

    const h = document.createElement('h3');
    h.style.margin = '0';
    h.style.fontSize = '14px';
    h.textContent = titleEl?.textContent || '当前会话';
    card.append(h);

    const rows = [
      ['会话 ID', sid || '未选择'],
      ['工作区', pathEl?.textContent || '—'],
      ['模型', modelBtn?.textContent?.replace(/^◈\s*/, '') || '—'],
      ['权限', permBtn?.textContent?.replace(/^◎\s*/, '') || '—'],
      ['用量', usageEl?.textContent || (contextInfo?.summary || '—')],
    ];

    const dl = document.createElement('dl');
    dl.style.margin = '0';
    dl.style.display = 'grid';
    dl.style.gap = '6px';
    dl.style.fontSize = '12px';

    rows.forEach(([k, v]) => {
      const row = document.createElement('div');
      row.style.display = 'flex';
      row.style.justifyContent = 'space-between';
      row.style.gap = '8px';
      const dt = document.createElement('dt');
      dt.style.color = 'var(--liq-text-2)';
      dt.textContent = k;
      const dd = document.createElement('dd');
      dd.style.margin = '0';
      dd.style.fontFamily = k === '会话 ID' ? 'var(--font-mono)' : 'inherit';
      dd.style.overflow = 'hidden';
      dd.style.textOverflow = 'ellipsis';
      dd.style.whiteSpace = 'nowrap';
      dd.style.maxWidth = '200px';
      dd.title = v;
      dd.textContent = v;
      row.append(dt, dd);
      dl.append(row);
    });
    card.append(dl);

    if (sid) {
      const copyBtn = document.createElement('button');
      copyBtn.type = 'button';
      copyBtn.className = 'blora-button';
      copyBtn.dataset.variant = 'secondary';
      copyBtn.dataset.size = 'sm';
      copyBtn.textContent = '复制会话 ID';
      copyBtn.addEventListener('click', async () => {
        try {
          await navigator.clipboard.writeText(sid);
          window.BloraToast?.show('已复制会话 ID', 'success');
        } catch {}
      });
      card.append(copyBtn);
    }

    const quick = document.createElement('div');
    quick.style.display = 'flex';
    quick.style.flexWrap = 'wrap';
    quick.style.gap = '6px';
    [
      ['files', '打开文件编辑器'],
      ['terminal', '查看后台进程'],
      ['chat', '打开侧聊'],
      ['agents', '管理子代理'],
    ].forEach(([tab, label]) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'blora-button';
      b.dataset.variant = 'ghost';
      b.dataset.size = 'sm';
      b.textContent = label;
      b.addEventListener('click', () => switchTab(tab));
      quick.append(b);
    });

    pane.append(card, quick);
  }

  /* ---------- 2. Files + Editor Tab ---------- */
  async function loadFiles() {
    const sid = currentSessionId();
    const url = sid
      ? `/api/workspace/list?session_id=${encodeURIComponent(sid)}`
      : '/api/workspace/list';
    try {
      const data = await apiJson(url);
      state.files = Array.isArray(data?.files) ? data.files : Array.isArray(data) ? data : [];
    } catch {
      state.files = [];
    }
    renderFilesPane();
  }

  async function openDoc(filePath) {
    const existing = state.openDocs.find((d) => d.path === filePath);
    if (existing) {
      state.activeDocPath = filePath;
      renderFilesPane();
      return;
    }
    const sid = currentSessionId();
    const q = new URLSearchParams({ path: filePath });
    if (sid) q.set('session_id', sid);
    try {
      const res = await apiJson(`/api/workspace/file?${q.toString()}`);
      const content = typeof res === 'string' ? res : res?.content ?? '';
      state.openDocs.push({
        path: filePath,
        content,
        savedContent: content,
        dirty: false,
      });
      state.activeDocPath = filePath;
      renderFilesPane();
    } catch (err) {
      window.BloraToast?.show(`无法读取文件: ${err.message}`, 'danger');
    }
  }

  async function saveActiveDoc() {
    const doc = state.openDocs.find((d) => d.path === state.activeDocPath);
    if (!doc) return;
    const sid = currentSessionId();
    try {
      await apiJson('/api/workspace/file', {
        method: 'PUT',
        body: JSON.stringify({
          path: doc.path,
          content: doc.content,
          session_id: sid || undefined,
        }),
      });
      doc.savedContent = doc.content;
      doc.dirty = false;
      renderFilesPane();
      window.BloraToast?.show(`已保存 ${doc.path}`, 'success');
    } catch (err) {
      window.BloraToast?.show(`保存失败: ${err.message}`, 'danger');
    }
  }

  function renderFilesPane() {
    const pane = qs('rp-pane-files');
    if (!pane) return;
    pane.innerHTML = '';

    const searchRow = document.createElement('div');
    searchRow.style.display = 'flex';
    searchRow.style.gap = '6px';
    const filterInput = document.createElement('input');
    filterInput.className = 'blora-input';
    filterInput.placeholder = '筛选工作区文件…';
    filterInput.value = state.fileFilter;
    filterInput.addEventListener('input', () => {
      state.fileFilter = filterInput.value;
      renderFileList(listBox);
    });
    const refreshBtn = document.createElement('button');
    refreshBtn.type = 'button';
    refreshBtn.className = 'blora-button';
    refreshBtn.dataset.variant = 'ghost';
    refreshBtn.dataset.size = 'sm';
    refreshBtn.textContent = '刷新';
    refreshBtn.addEventListener('click', loadFiles);
    searchRow.append(filterInput, refreshBtn);
    pane.append(searchRow);

    const listBox = document.createElement('div');
    listBox.style.maxHeight = state.activeDocPath ? '140px' : '260px';
    listBox.style.overflowY = 'auto';
    listBox.style.display = 'flex';
    listBox.style.flexDirection = 'column';
    listBox.style.gap = '2px';
    renderFileList(listBox);
    pane.append(listBox);

    if (state.openDocs.length > 0) {
      const tabsBar = document.createElement('div');
      tabsBar.className = 'ba-editor-tabs';
      state.openDocs.forEach((doc) => {
        const tab = document.createElement('button');
        tab.type = 'button';
        tab.className = `ba-editor-tab${doc.path === state.activeDocPath ? ' is-active' : ''}`;
        const name = doc.path.split('/').pop() || doc.path;
        tab.textContent = `${doc.dirty ? '• ' : ''}${name}`;
        tab.title = doc.path;
        tab.addEventListener('click', () => {
          state.activeDocPath = doc.path;
          renderFilesPane();
        });
        const close = document.createElement('span');
        close.textContent = '×';
        close.style.opacity = '0.6';
        close.addEventListener('click', (e) => {
          e.stopPropagation();
          state.openDocs = state.openDocs.filter((d) => d.path !== doc.path);
          if (state.activeDocPath === doc.path) {
            state.activeDocPath = state.openDocs[0]?.path || null;
          }
          renderFilesPane();
        });
        tab.append(close);
        tabsBar.append(tab);
      });
      pane.append(tabsBar);
    }

    const activeDoc = state.openDocs.find((d) => d.path === state.activeDocPath);
    if (activeDoc) {
      const toolbar = document.createElement('div');
      toolbar.style.display = 'flex';
      toolbar.style.justifyContent = 'space-between';
      toolbar.style.alignItems = 'center';
      toolbar.style.gap = '6px';

      const pathLabel = document.createElement('span');
      pathLabel.style.fontSize = '11px';
      pathLabel.style.fontFamily = 'var(--font-mono)';
      pathLabel.style.color = 'var(--liq-text-2)';
      pathLabel.style.overflow = 'hidden';
      pathLabel.style.textOverflow = 'ellipsis';
      pathLabel.textContent = activeDoc.path;

      const saveBtn = document.createElement('button');
      saveBtn.type = 'button';
      saveBtn.className = 'blora-button';
      saveBtn.dataset.variant = activeDoc.dirty ? 'primary' : 'secondary';
      saveBtn.dataset.size = 'sm';
      saveBtn.textContent = activeDoc.dirty ? '保存 (Ctrl+S)' : '已保存';
      saveBtn.addEventListener('click', saveActiveDoc);
      toolbar.append(pathLabel, saveBtn);

      const editor = document.createElement('textarea');
      editor.className = 'ba-editor-textarea';
      editor.value = activeDoc.content;
      editor.spellcheck = false;
      editor.addEventListener('input', () => {
        activeDoc.content = editor.value;
        activeDoc.dirty = activeDoc.content !== activeDoc.savedContent;
        saveBtn.dataset.variant = activeDoc.dirty ? 'primary' : 'secondary';
        saveBtn.textContent = activeDoc.dirty ? '保存 (Ctrl+S)' : '已保存';
      });
      editor.addEventListener('keydown', (e) => {
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
          e.preventDefault();
          saveActiveDoc();
        }
      });
      pane.append(toolbar, editor);
    }
  }

  function renderFileList(container) {
    container.innerHTML = '';
    const q = state.fileFilter.trim().toLowerCase();
    const filtered = state.files
      .filter((f) => !q || String(f).toLowerCase().includes(q))
      .slice(0, 80);
    if (filtered.length === 0) {
      const empty = document.createElement('p');
      empty.style.fontSize = '12px';
      empty.style.color = 'var(--liq-text-3)';
      empty.textContent = '没有匹配的工作区文件';
      container.append(empty);
      return;
    }
    filtered.forEach((f) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'blora-button';
      btn.dataset.variant = f === state.activeDocPath ? 'secondary' : 'ghost';
      btn.dataset.size = 'sm';
      btn.style.justifyContent = 'flex-start';
      btn.style.fontFamily = 'var(--font-mono)';
      btn.style.fontSize = '11.5px';
      btn.textContent = String(f);
      btn.addEventListener('click', () => openDoc(String(f)));
      container.append(btn);
    });
  }

  /* ---------- 3. Terminal / Processes Tab ---------- */
  async function loadProcesses() {
    try {
      const data = await apiJson('/api/processes');
      state.processes = Array.isArray(data?.processes) ? data.processes : Array.isArray(data) ? data : [];
      if (!state.selectedProcId && state.processes.length > 0) {
        state.selectedProcId = state.processes[0].id || state.processes[0].process_id;
      }
      if (state.selectedProcId) {
        const out = await apiJson(`/api/processes/${encodeURIComponent(state.selectedProcId)}/output`);
        state.procOutput = typeof out === 'string' ? out : out?.output || JSON.stringify(out, null, 2);
      }
    } catch {
      state.processes = [];
    }
    renderTerminalPane();
  }

  function renderTerminalPane() {
    const pane = qs('rp-pane-terminal');
    if (!pane) return;
    pane.innerHTML = '';

    const bar = document.createElement('div');
    bar.style.display = 'flex';
    bar.style.justifyContent = 'space-between';
    bar.style.alignItems = 'center';
    bar.style.gap = '6px';

    const label = document.createElement('span');
    label.style.fontSize = '12px';
    label.style.color = 'var(--liq-text-2)';
    label.textContent = `后台进程 (${state.processes.length})`;

    const refresh = document.createElement('button');
    refresh.type = 'button';
    refresh.className = 'blora-button';
    refresh.dataset.variant = 'ghost';
    refresh.dataset.size = 'sm';
    refresh.textContent = '刷新输出';
    refresh.addEventListener('click', loadProcesses);
    bar.append(label, refresh);
    pane.append(bar);

    if (state.processes.length > 0) {
      const select = document.createElement('select');
      select.className = 'blora-input';
      state.processes.forEach((p) => {
        const id = p.id || p.process_id;
        const opt = document.createElement('option');
        opt.value = id;
        opt.textContent = `${p.command || id} (${p.status || 'running'})`;
        opt.selected = id === state.selectedProcId;
        select.append(opt);
      });
      select.addEventListener('change', () => {
        state.selectedProcId = select.value;
        loadProcesses();
      });
      pane.append(select);
    }

    const pre = document.createElement('pre');
    pre.className = 'ba-terminal-surface';
    pre.textContent =
      state.procOutput ||
      '暂无进程输出。\n提示：在主对话中运行命令或工具后，后台进程输出会实时显示在这里。';
    pane.append(pre);
  }

  /* ---------- 4. Independent Side Chat Tab ---------- */
  async function loadSideHistory() {
    if (!state.sideSessionId) return;
    try {
      const data = await apiJson(
        `/api/sessions/${encodeURIComponent(state.sideSessionId)}/events/history?limit=40`
      );
      const events = Array.isArray(data?.events) ? data.events : [];
      const msgs = [];
      events.forEach((ev) => {
        const k = ev.kind || ev.type;
        if (k === 'UserMessage' || k === 'user_message') {
          msgs.push({ role: 'user', text: ev.text || ev.content || '' });
        } else if (k === 'AssistantText' || k === 'assistant_text' || k === 'AssistantMessage') {
          const text = ev.text || ev.delta || ev.content || '';
          if (msgs.length && msgs[msgs.length - 1].role === 'assistant') {
            msgs[msgs.length - 1].text += text;
          } else {
            msgs.push({ role: 'assistant', text });
          }
        }
      });
      state.sideMessages = msgs;
    } catch {}
  }

  async function sendSidePrompt(text) {
    if (!text.trim() || state.sideBusy) return;
    state.sideBusy = true;
    try {
      if (!state.sideSessionId) {
        const created = await apiJson('/api/sessions', {
          method: 'POST',
          body: JSON.stringify({ title: '侧聊', mode: 'code' }),
        });
        state.sideSessionId = created.id || created.session_id;
      }
      state.sideMessages.push({ role: 'user', text });
      renderSideChat();
      await apiJson(`/api/sessions/${encodeURIComponent(state.sideSessionId)}/run`, {
        method: 'POST',
        body: JSON.stringify({ prompt: text, mode: 'code' }),
      });
      setTimeout(async () => {
        await loadSideHistory();
        state.sideBusy = false;
        renderSideChat();
      }, 1200);
    } catch (err) {
      state.sideBusy = false;
      window.BloraToast?.show(`侧聊发送失败: ${err.message}`, 'danger');
      renderSideChat();
    }
  }

  function renderSideChat() {
    const pane = qs('rp-pane-chat');
    if (!pane) return;
    pane.innerHTML = '';

    const head = document.createElement('div');
    head.style.display = 'flex';
    head.style.justifyContent = 'space-between';
    head.style.alignItems = 'center';
    const title = document.createElement('span');
    title.style.fontSize = '12px';
    title.style.color = 'var(--liq-text-2)';
    title.textContent = state.sideSessionId ? `侧聊 · ${state.sideSessionId.slice(0, 8)}` : '独立侧聊会话';
    const newBtn = document.createElement('button');
    newBtn.type = 'button';
    newBtn.className = 'blora-button';
    newBtn.dataset.variant = 'ghost';
    newBtn.dataset.size = 'sm';
    newBtn.textContent = '新侧聊';
    newBtn.addEventListener('click', () => {
      state.sideSessionId = null;
      state.sideMessages = [];
      renderSideChat();
    });
    head.append(title, newBtn);

    const list = document.createElement('div');
    list.style.flex = '1 1 auto';
    list.style.minHeight = '160px';
    list.style.overflowY = 'auto';
    list.style.display = 'flex';
    list.style.flexDirection = 'column';
    list.style.gap = '8px';

    if (state.sideMessages.length === 0) {
      const empty = document.createElement('p');
      empty.style.fontSize = '12px';
      empty.style.color = 'var(--liq-text-3)';
      empty.textContent = '在这里发起独立侧聊，不打断主对话上下文。';
      list.append(empty);
    } else {
      state.sideMessages.forEach((m) => {
        const bubble = document.createElement('div');
        bubble.style.padding = '8px 10px';
        bubble.style.borderRadius = '14px';
        bubble.style.fontSize = '12.5px';
        bubble.style.whiteSpace = 'pre-wrap';
        bubble.style.background = m.role === 'user' ? 'var(--liq-accent-soft)' : 'var(--sheet-2)';
        bubble.textContent = `${m.role === 'user' ? '你' : 'Blora'}: ${m.text}`;
        list.append(bubble);
      });
    }

    const form = document.createElement('form');
    form.style.display = 'flex';
    form.style.gap = '6px';
    const input = document.createElement('input');
    input.className = 'blora-input';
    input.placeholder = '输入侧聊消息…';
    const send = document.createElement('button');
    send.type = 'submit';
    send.className = 'blora-button';
    send.dataset.variant = 'primary';
    send.dataset.size = 'sm';
    send.disabled = state.sideBusy;
    send.textContent = state.sideBusy ? '发送中' : '发送';
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const val = input.value;
      input.value = '';
      sendSidePrompt(val);
    });
    form.append(input, send);

    pane.append(head, list, form);
  }

  /* ---------- 5. Subagents Tab ---------- */
  async function loadAgents() {
    const pane = qs('rp-pane-agents');
    if (!pane) return;
    const sid = currentSessionId();
    pane.innerHTML = '';

    const bar = document.createElement('div');
    bar.style.display = 'flex';
    bar.style.justifyContent = 'space-between';
    bar.style.alignItems = 'center';
    const filterBtn = document.createElement('button');
    filterBtn.type = 'button';
    filterBtn.className = 'blora-button';
    filterBtn.dataset.variant = 'ghost';
    filterBtn.dataset.size = 'sm';
    filterBtn.textContent = state.agentsFilter === 'all' ? '显示: 全部' : '显示: 运行中';
    filterBtn.addEventListener('click', () => {
      state.agentsFilter = state.agentsFilter === 'all' ? 'active' : 'all';
      loadAgents();
    });
    const refreshBtn = document.createElement('button');
    refreshBtn.type = 'button';
    refreshBtn.className = 'blora-button';
    refreshBtn.dataset.variant = 'ghost';
    refreshBtn.dataset.size = 'sm';
    refreshBtn.textContent = '刷新';
    refreshBtn.addEventListener('click', loadAgents);
    bar.append(filterBtn, refreshBtn);
    pane.append(bar);

    if (!sid) {
      const p = document.createElement('p');
      p.style.fontSize = '12px';
      p.style.color = 'var(--liq-text-3)';
      p.textContent = '请先选择一个会话。';
      pane.append(p);
      return;
    }

    let agents = [];
    try {
      const data = await apiJson(`/api/sessions/${encodeURIComponent(sid)}/agents`);
      agents = Array.isArray(data?.agents) ? data.agents : Array.isArray(data) ? data : [];
    } catch {}

    const visible =
      state.agentsFilter === 'active'
        ? agents.filter((a) => ['running', 'pending', 'queued', 'active'].includes(String(a.status).toLowerCase()))
        : agents;

    if (visible.length === 0) {
      const p = document.createElement('p');
      p.style.fontSize = '12px';
      p.style.color = 'var(--liq-text-3)';
      p.textContent = '当前会话没有子代理。';
      pane.append(p);
      return;
    }

    visible.forEach((a) => {
      const card = document.createElement('div');
      card.className = 'ba-dialog__card';
      card.style.display = 'grid';
      card.style.gap = '6px';

      const top = document.createElement('div');
      top.style.display = 'flex';
      top.style.justifyContent = 'space-between';
      const name = document.createElement('strong');
      name.style.fontSize = '12.5px';
      name.textContent = a.role || a.name || a.id;
      const status = document.createElement('span');
      status.className = 'blora-tag';
      status.textContent = a.status || 'unknown';
      top.append(name, status);
      card.append(top);

      if (a.summary) {
        const sum = document.createElement('p');
        sum.style.margin = '0';
        sum.style.fontSize = '12px';
        sum.style.color = 'var(--liq-text-2)';
        sum.textContent = a.summary;
        card.append(sum);
      }

      const actions = document.createElement('div');
      actions.style.display = 'flex';
      actions.style.gap = '6px';
      const aid = a.id || a.agent_id;
      if (aid) {
        const cancelBtn = document.createElement('button');
        cancelBtn.type = 'button';
        cancelBtn.className = 'blora-button';
        cancelBtn.dataset.variant = 'ghost';
        cancelBtn.dataset.size = 'sm';
        cancelBtn.textContent = '停止';
        cancelBtn.addEventListener('click', async () => {
          await apiJson(`/api/agents/${encodeURIComponent(aid)}/cancel`, { method: 'POST', body: '{}' });
          loadAgents();
        });
        actions.append(cancelBtn);
      }
      card.append(actions);
      pane.append(card);
    });
  }

  /* ---------- Init & Resizer ---------- */
  function init() {
    try {
      const savedWidth = parseInt(localStorage.getItem(STORAGE_WIDTH) || '', 10);
      if (savedWidth >= 280 && savedWidth <= 640) state.width = savedWidth;
      const savedTab = localStorage.getItem(STORAGE_TAB);
      if (savedTab) state.tab = savedTab;
    } catch {}

    qs('toggle-right-panel')?.addEventListener('click', () => setOpen(!state.open));
    qs('close-right-panel')?.addEventListener('click', () => setOpen(false));

    qs('rp-tabs')?.querySelectorAll('.ba-droplet-tab').forEach((btn) => {
      btn.addEventListener('click', () => switchTab(btn.dataset.rpTab));
    });

    const resizer = qs(RESIZER_ID);
    const panel = qs(PANEL_ID);
    if (resizer && panel) {
      let dragging = false;
      resizer.addEventListener('pointerdown', (e) => {
        dragging = true;
        resizer.classList.add('is-dragging');
        resizer.setPointerCapture(e.pointerId);
      });
      resizer.addEventListener('pointermove', (e) => {
        if (!dragging) return;
        const rect = panel.getBoundingClientRect();
        const next = Math.min(640, Math.max(280, rect.right - e.clientX));
        state.width = Math.round(next);
        panel.style.width = `${state.width}px`;
      });
      resizer.addEventListener('pointerup', () => {
        if (!dragging) return;
        dragging = false;
        resizer.classList.remove('is-dragging');
        try {
          localStorage.setItem(STORAGE_WIDTH, String(state.width));
        } catch {}
      });
    }

    switchTab(state.tab);
    try {
      if (localStorage.getItem(STORAGE_OPEN) === '1') setOpen(true);
    } catch {}
  }

  window.BloraRightPanel = {
    open: (tab) => {
      if (tab) switchTab(tab);
      setOpen(true);
    },
    close: () => setOpen(false),
    toggle: () => setOpen(!state.open),
    refresh: refreshActiveTab,
    openFile: (path) => {
      switchTab('files');
      setOpen(true);
      openDoc(path);
    },
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
