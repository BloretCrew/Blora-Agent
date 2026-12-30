(function () {
  'use strict';

  const $ = name => document.getElementById(`baRp${name}`);
  const root = document.getElementById('bloraAgentPage');
  const panel = document.getElementById('baRightPanel');
  const toggleButton = document.getElementById('baRightToggle');
  const resizer = document.getElementById('baRightResizer');
  const body = panel.parentElement;
  const hasDesktopBridge = () => typeof window !== 'undefined'
    && typeof window.__TAURI_INTERNALS__?.invoke === 'function';
  const desktopInvoke = (command, args) => {
    const invoke = window.__TAURI_INTERNALS__?.invoke;
    return typeof invoke === 'function' ? invoke(command, args) : null;
  };
  const panes = { files: $('Files'), terminal: $('Terminal'), chat: $('Chat'), browser: $('Browser') };
  const names = { files: '文件', terminal: '终端', chat: '侧边对话', browser: '浏览器' };
  const icons = { files: 'folder-16-regular', terminal: 'code-20-regular', chat: 'chat-16-regular', browser: 'globe-16-regular' };
  if (hasDesktopBridge()) {
    panes.artifacts = $('Artifacts');
    names.artifacts = '产物';
    icons.artifacts = 'document-text-16-regular';
    for (const option of document.querySelectorAll('#baRpAdd option[data-ba-desktop-only]')) option.hidden = false;
  }
  const enc = encodeURIComponent;
  const tabs = new Set();
  const drafts = new Map(); // Unsaved text never leaves this page or crosses session boundaries.
  function read(key) { try { return localStorage.getItem(`blora-rp-${key}`); } catch (_) { return null; } }
  function store(key, value) { try { localStorage.setItem(`blora-rp-${key}`, value); } catch (_) {} }
  let expanded = read('open') === '1' || (read('open') === null && window.innerWidth >= 1248);
  let active = Object.hasOwn(names, read('tab')) ? read('tab') : 'files';
  let width = Math.min(640, Math.max(280, Number(read('width')) || 360));
  let page, connector, session, key, view, file, process, directory = '';
  let starTimer, heartbeat, noticeTimer;

  const mainReserve = 240 + 24 + 88 * 8;
  const raf = fn => (typeof requestAnimationFrame === 'function'
    ? requestAnimationFrame(fn)
    : setTimeout(fn, 16));
  let layoutFrame = null;
  let widthStoreTimer = null;
  function layout() {
    layoutFrame = null;
    // Keep at least 88 monospace columns for the main transcript, or float over it.
    const available = body.clientWidth - mainReserve;
    const drawer = available < 280 || window.innerWidth <= 800;
    body.classList.toggle('ba-rp-drawer', drawer);
    body.classList.toggle('ba-rp-open', !panel.hidden);
    resizer.hidden = panel.hidden || drawer;
    const actual = Math.min(width, Math.max(280, available));
    body.style.setProperty('--ba-right-width', `${actual}px`);
    resizer.setAttribute('aria-valuenow', actual);
    resizer.setAttribute('aria-valuemin', 280);
    resizer.setAttribute('aria-valuemax', Math.max(280, Math.min(640, available)));
  }
  function scheduleLayout() {
    if (layoutFrame !== null) return;
    layoutFrame = raf(layout);
  }
  function persistWidth() {
    if (widthStoreTimer !== null) {
      clearTimeout(widthStoreTimer);
      widthStoreTimer = null;
    }
    store('width', width);
  }
  function resize(value) {
    width = Math.max(280, Math.min(640, body.clientWidth - mainReserve, value));
    scheduleLayout();
    if (widthStoreTimer !== null) clearTimeout(widthStoreTimer);
    widthStoreTimer = setTimeout(() => {
      widthStoreTimer = null;
      store('width', width);
    }, 160);
  }
  let dragRight = 0;
  resizer.onpointerdown = e => {
    if (e.button !== 0) return;
    dragRight = body.getBoundingClientRect().right;
    resizer.setPointerCapture(e.pointerId);
  };
  resizer.onpointermove = e => {
    if (resizer.hasPointerCapture(e.pointerId)) resize(dragRight - e.clientX);
  };
  resizer.onpointerup = () => persistWidth();
  resizer.onpointercancel = () => persistWidth();
  resizer.onkeydown = e => {
    if (['ArrowLeft', 'ArrowRight'].includes(e.key)) {
      e.preventDefault();
      resize(panel.offsetWidth + (e.key === 'ArrowLeft' ? 16 : -16));
      persistWidth();
    }
  };
  if (window.ResizeObserver) new ResizeObserver(scheduleLayout).observe(body);
  else window.addEventListener('resize', scheduleLayout);

  function hint(text = '') {
    $('Hint').textContent = text;
    $('Hint').hidden = !text;
  }
  function busy() {
    const loading = !!(view?.pending || view?.requestId);
    const star = $('Star');
    if (!star) return;
    star.hidden = !loading;
    if (typeof page?.mountBloraLoader === 'function') {
      page.mountBloraLoader(star, loading);
    } else if (loading && typeof page?.bloraStar === 'function') {
      star.textContent = page.bloraStar(0);
    }
  }
  function stop() {
    const v = view;
    clearTimeout(v?.retry);
    clearTimeout(v?.poll);
    v?.abort.abort();
    view = null;
    busy();
    hint();
  }
  // Every operation belongs to one visible pane. Late responses, even from a
  // fetch implementation that ignores abort, must not mutate the next pane.
  async function task(fn) {
    const v = view;
    if (!v || v.pending) return;
    v.pending = true;
    hint();
    busy();
    try { await fn(v); }
    catch (error) {
      if (view === v) hint(error.message || t('请求失败'));
    } finally {
      if (view === v) { v.pending = false; busy(); chatControls(v); }
    }
  }
  async function api(v, path, data, method = 'POST') {
    const options = { credentials: 'same-origin', signal: v.abort.signal };
    if (data) Object.assign(options, {
      method, body: JSON.stringify(data), headers: await page.csrfHeaders({ 'Content-Type': 'application/json' }),
    });
    const response = await fetch(`/api/connectors${path}`, options);
    const result = await response.json();
    v.abort.signal.throwIfAborted();
    if (!response.ok) {
      if (method === 'PUT' && response.status === 409 && !['connector_offline', 'unsupported_capability'].includes(result.code)) {
        throw new Error(t('文件版本冲突，草稿已保留。请复制修改后重新打开文件。'));
      }
      throw new Error(result.error || t('请求失败'));
    }
    return result;
  }
  const supports = capability => connector?.capabilities?.includes(capability);
  function row(text, onClick) {
    const button = document.createElement('button');
    button.type = 'button';
    button.textContent = button.title = text;
    button.onclick = onClick;
    return button;
  }
  function renderTabs() {
    $('Tabs').replaceChildren();
    for (const tab of tabs) {
      const button = row('', () => open(tab));
      const iconEl = document.createElement('span');
      iconEl.setAttribute('data-fluent-icon', icons[tab]);
      iconEl.setAttribute('data-fluent-size', '16');
      iconEl.setAttribute('aria-hidden', 'true');
      const labelEl = document.createElement('span');
      labelEl.textContent = t(names[tab]);
      button.title = labelEl.textContent;
      button.append(iconEl, labelEl);
      button.id = `baRpTab-${tab}`;
      button.setAttribute('role', 'tab');
      button.setAttribute('aria-selected', String(tab === active));
      button.setAttribute('aria-controls', panes[tab].id);
      button.tabIndex = tab === active ? 0 : -1;
      $('Tabs').append(button);
    }
    $('Title').textContent = t({ files: '工作区文件', terminal: '终端', artifacts: '产物', chat: '侧边对话', browser: '内置浏览器' }[active]);
  }
  function refresh() {
    if (panel.hidden) return;
    if (active !== 'browser') window.BaBrowser?.unmount?.();
    stop();
    for (const pane of Object.values(panes)) pane.hidden = true;
    $('Refresh').disabled = true;
    const required = { files: 'files.read', terminal: 'processes.read', artifacts: 'files.read', chat: 'sessions.read', browser: null }[active];
    if (required && !supports(required)) return hint(t('连接器版本过旧，请升级本机 Blora 后重试。'));
    if (!session?.threadId || !session.daemonSessionId) return hint(t('请先打开本机会话或发送首条消息。'));
    if (active === 'chat' && !session.workspaceId) return hint(t('未获取当前会话工作区，请重新打开会话。'));
    $('Refresh').disabled = false;
    panes[active].hidden = false;
    view = {
      abort: new AbortController(),
      base: `/threads/${enc(session.threadId)}`,
      ready: false,
      after: 0,
      side: null,
      approvals: [],
      inputs: [],
    };
    if (active === 'browser') {
      $('Refresh').disabled = true;
      window.BaBrowser?.mount({ page, session, panel: panes.browser, connector, hint });
      return;
    }
    if (active === 'files') { editor(); return task(v => list(v, directory)); }
    if (active === 'terminal') {
      const pty = supports('terminal.pty') && !!window.BaPty;
      $('ShellBar').hidden = !pty;
      if (pty) {
        window.BaPty.mount({
          page,
          connector,
          base: `/api/sessions/${enc(session.daemonSessionId)}/terminal`,
          signal: view.abort.signal,
        });
      }
      return task(processes);
    }
    if (active === 'artifacts') {
      return task(artifacts);
    }
    if (active === 'chat') {
      $('Messages').replaceChildren();
      $('Pending').replaceChildren();
      $('Pending')._baPendingSignature = null;
      $('RunStatus').textContent = '';
      $('Send').disabled = true;
      $('Stop').hidden = true;
      return task(history);
    }
  }
  function open(tab = active) {
    if (!connector || !Object.hasOwn(names, tab)) return;
    if (!panel.hidden && active === tab && view) return;
    expanded = true;
    active = tab;
    tabs.add(tab);
    store('tab', tab);
    store('open', '1');
    panel.hidden = false;
    toggleButton.setAttribute('aria-expanded', 'true');
    renderTabs();
    layout();
    return refresh();
  }
  function hide() {
    stop();
    window.BaBrowser?.unmount?.();
    panel.hidden = true;
    toggleButton.setAttribute('aria-expanded', 'false');
    layout();
  }
  function close() {
    expanded = false;
    store('open', '0');
    hide();
    toggleButton.focus();
  }
  function toggle() { if (panel.hidden) { open(); panel.focus(); } else close(); }
  function removeTab() {
    if (active === 'files' && !dismiss()) return;
    if (active === 'chat') {
      $('Prompt').value = '';
      $('Messages').replaceChildren();
      $('Pending').replaceChildren();
      $('Pending')._baPendingSignature = null;
      $('RunStatus').textContent = '';
    }
    tabs.delete(active);
    if (tabs.size) open([...tabs].at(-1));
    else close();
  }
  let capabilityOwner = null;
  let capabilitySignature = '[]';
  function capabilitiesKey(target) {
    const list = target?.capabilities;
    if (list === capabilityOwner) return capabilitySignature;
    capabilityOwner = list;
    capabilitySignature = JSON.stringify(Array.isArray(list) ? list : []);
    return capabilitySignature;
  }
  function sync(owner, connectorInfo, context, local, switching = false) {
    page = owner;
    const visible = root.classList.contains('active');
    if (visible && local && !heartbeat) {
      let pending = false;
      heartbeat = setInterval(async () => {
        if (pending || document.hidden) return;
        pending = true;
        try { await page.loadConnectors(true); } finally { pending = false; }
      }, 10000);
    } else if (!visible || !local) { clearInterval(heartbeat); heartbeat = null; }
    // A session switch temporarily clears the session context. Keep the
    // current panel state and stay silent until the next session resolves.
    if (switching) { $('Notice').hidden = true; return; }
    const activeConnector = local === true && connectorInfo && connectorInfo.online !== false && context?.threadId
      ? connectorInfo
      : null;
    const online = visible ? activeConnector : null;
    const next = online
      ? `${online.id}\u0000${online.online !== false}\u0000${context?.threadId || ''}\u0000${context?.daemonSessionId || ''}\u0000${context?.workspaceId || ''}`
      : null;
    if (key === next && capabilitiesKey(connector) === capabilitiesKey(online)) return;
    // Missing session context is not a connector disconnect and must never
    // surface the offline banner.
    const disconnected = !!connector && visible
      && (local !== true || !connectorInfo || connectorInfo.online === false);
    if (disconnected) {
      $('Notice').textContent = local ? t('连接器已离线，本机面板已隐藏。') : t('已离开本机模式，本机面板已隐藏。');
      $('Notice').hidden = false;
      clearTimeout(noticeTimer);
      noticeTimer = setTimeout(() => { $('Notice').hidden = true; }, 5000);
    } else $('Notice').hidden = true;
    if (key && dirty()) drafts.set(key, file);
    window.BaBrowser?.unmount?.();
    hide();
    connector = online;
    session = online && context;
    key = next;
    toggleButton.hidden = !online;
    file = drafts.get(key);
    drafts.delete(key);
    directory = file?.path.split('/').slice(0, -1).join('/') || '';
    process = null;
    for (const name of ['Entries', 'Filename', 'Path', 'Processes', 'Output', 'Status', 'ArtifactList', 'Messages', 'Pending', 'RunStatus', 'Shell']) $(name).replaceChildren();
    $('Pending')._baPendingSignature = null;
    $('Contents').value = '';
    $('Prompt').value = '';
    $('RunStatus').textContent = '';
    $('ShellStatus').textContent = '';
    $('ShellBar').hidden = true;
    $('Shell').hidden = true;
    $('StartShell').hidden = false;
    $('StartShell').disabled = false;
    $('EndShell').hidden = true;
    $('Send').disabled = true;
    $('Stop').hidden = true;
    $('Kill').hidden = true;
    if (online && expanded && (context || !body.classList.contains('ba-rp-drawer'))) open();
  }
  let syncFrame = null;
  new MutationObserver(() => {
    if (syncFrame !== null) return;
    syncFrame = raf(() => {
      syncFrame = null;
      page?.syncRightPanel();
    });
  }).observe(root, { attributes: true, attributeFilter: ['class'] });

  // Files: preserve the read revision and the original line endings on save.
  function dirty() { return file && file.text !== file.original; }
  function discard() { return !dirty() || confirm(t('放弃文件未保存的修改？')); }
  function dismiss() {
    if (!discard()) return false;
    file = null;
    editor();
    return true;
  }
  function editor() {
    $('Editor').hidden = !file;
    $('Contents').value = file?.text || '';
    $('Contents').readOnly = !supports('files.write');
    $('Save').hidden = $('Contents').readOnly;
    editorStatus();
  }
  function editorStatus() {
    $('Filename').textContent = file ? `${dirty() ? '* ' : ''}${file.path}${$('Contents').readOnly ? t('（只读）') : ''}` : '';
    $('Save').disabled = !dirty();
  }
  function fileIconInfo(entry) {
    if (entry.directory) return { icon: 'folder-16-regular', kind: 'folder' };
    const name = String(entry.name || '').toLowerCase();
    const ext = name.includes('.') ? name.slice(name.lastIndexOf('.') + 1) : '';
    if (name.startsWith('.env') || ['pem', 'key', 'crt', 'cer'].includes(ext)) {
      return { icon: 'key-16-regular', kind: 'lock' };
    }
    if (ext === 'lock' || name.endsWith('-lock.json') || name.endsWith('.lock')) {
      return { icon: 'lock-closed-16-regular', kind: 'lock' };
    }
    if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'ico', 'bmp', 'avif'].includes(ext)) {
      return { icon: 'image-16-regular', kind: 'image' };
    }
    if (['html', 'htm'].includes(ext)) {
      return { icon: 'globe-16-regular', kind: 'web' };
    }
    if (['js', 'mjs', 'cjs', 'ts', 'tsx', 'jsx', 'py', 'go', 'rs', 'java', 'c', 'cc', 'cpp', 'h', 'hpp', 'cs', 'rb', 'php', 'sh', 'bash', 'zsh', 'css', 'scss', 'less', 'vue', 'svelte'].includes(ext)) {
      return { icon: 'code-20-regular', kind: 'code' };
    }
    if (['json', 'yaml', 'yml', 'toml', 'ini', 'conf', 'config', 'xml'].includes(ext) || name === 'dockerfile' || name.startsWith('.')) {
      return { icon: 'options-16-regular', kind: 'config' };
    }
    if (['sql', 'db', 'sqlite', 'sqlite3', 'csv', 'tsv'].includes(ext)) {
      return { icon: 'database-20-regular', kind: 'data' };
    }
    if (['zip', 'tar', 'gz', 'tgz', 'bz2', 'xz', '7z', 'rar'].includes(ext)) {
      return { icon: 'archive-20-regular', kind: 'archive' };
    }
    if (['md', 'mdx', 'txt', 'log', 'pdf', 'doc', 'docx', 'rst'].includes(ext)) {
      return { icon: 'document-text-16-regular', kind: 'doc' };
    }
    return { icon: 'document-16-regular', kind: 'file' };
  }
  async function list(v, path) {
    const { entries } = await api(v, `${v.base}/files?path=${enc(path)}`);
    directory = path;
    $('Path').textContent = `/${path}`;
    $('Up').disabled = !path;
    $('Entries').replaceChildren();
    entries.sort((a, b) => Number(b.directory) - Number(a.directory) || a.name.localeCompare(b.name));
    for (const entry of entries) {
      const child = path ? `${path}/${entry.name}` : entry.name;
      const meta = fileIconInfo(entry);
      const button = row('', () => entry.directory ? task(current => list(current, child)) : openFile(child));
      button.className = 'ba-rp-entry';
      button.dataset.kind = meta.kind;
      button.title = entry.name;
      const iconEl = document.createElement('span');
      iconEl.className = 'ba-rp-entry__icon';
      iconEl.setAttribute('data-fluent-icon', meta.icon);
      iconEl.setAttribute('data-fluent-size', '16');
      iconEl.setAttribute('aria-hidden', 'true');
      const nameEl = document.createElement('span');
      nameEl.className = 'ba-rp-entry__name';
      nameEl.textContent = entry.name;
      button.append(iconEl, nameEl);
      if (entry.directory) {
        const chev = document.createElement('span');
        chev.className = 'ba-rp-entry__chev';
        chev.setAttribute('data-fluent-icon', 'chevron-right-16-regular');
        chev.setAttribute('data-fluent-size', '16');
        chev.setAttribute('aria-hidden', 'true');
        button.append(chev);
      }
      $('Entries').append(button);
    }
    if (!entries.length) {
      const empty = document.createElement('p');
      empty.className = 'ba-rp-empty';
      empty.textContent = t('空目录');
      $('Entries').append(empty);
    }
  }
  async function openFile(path) {
    const origin = session;
    if (active !== 'files' || panel.hidden) await open('files');
    if (origin !== session || active !== 'files' || !view || !discard()) return;
    return task(async v => {
      const before = file?.text;
      const { contents, revision } = await api(v, `${v.base}/files/content?path=${enc(path)}`);
      if (before !== file?.text && !discard()) return;
      const text = contents.replace(/\r\n/g, '\n');
      file = { path, text, original: text, revision, crlf: contents.includes('\r\n') };
      editor();
    });
  }
  $('Contents').oninput = () => { file.text = $('Contents').value; editorStatus(); };
  $('Dismiss').onclick = dismiss;
  $('Up').onclick = () => task(v => list(v, directory.split('/').slice(0, -1).join('/')));
  $('Save').onclick = () => task(async v => {
    if (!dirty() || !supports('files.write')) return;
    const target = file;
    const { path, text, revision: expectedRevision } = target;
    const contents = target.crlf ? text.replace(/\n/g, '\r\n') : text;
    const result = await api(v, `${v.base}/files/content`, { path, contents, expectedRevision }, 'PUT');
    if (file !== target) return;
    if (!result.written || !result.revision) throw new Error(t('保存失败，草稿已保留。'));
    file.original = text;
    file.revision = result.revision;
    editorStatus();
    hint(t('已保存'));
  });

  // Background process viewer only. Never interpret output as HTML or shell input.
  async function output(v, item) {
    const result = await api(v, `${v.base}/processes/${enc(item.id)}/output?all=1`);
    process = item;
    $('Output').textContent = result.output;
    $('Status').textContent = `${item.id} · ${result.status}${result.truncated ? t('（输出已截断）') : ''}`;
    $('Kill').hidden = !supports('processes.kill') || result.status !== 'running';
    for (const button of $('Processes').children) button.setAttribute('aria-pressed', String(button.dataset.id === String(item.id)));
  }
  async function processes(v) {
    const { processes: items } = await api(v, `${v.base}/processes?all=1`);
    $('Processes').replaceChildren();
    $('Output').textContent = $('Status').textContent = '';
    $('Kill').hidden = true;
    for (const item of items) {
      const button = row(`${item.status} · ${item.command}`, () => task(current => output(current, item)));
      button.dataset.id = item.id;
      $('Processes').append(button);
    }
    if (!items.length) { $('Processes').textContent = t('暂无后台进程'); process = null; return; }
    await output(v, items.find(item => item.id === process?.id) || items[0]);
  }
  $('Kill').onclick = () => task(async v => {
    if (!process || !supports('processes.kill') || !confirm(`${t('终止后台进程？')}\n${process.command}`)) return;
    const { message } = await api(v, `${v.base}/processes/${enc(process.id)}/kill?all=1`, {});
    hint(message);
    await processes(v);
  });

  // Side chat owns its cursor, run, stream, pending set and reconnect timers.
  // Only the SSE decoder and CSRF plumbing are shared with the main transcript.
  function scrollSideEnd(v) {
    if (view !== v) return;
    const list = $('Messages');
    if (list._scrollFrame != null) return;
    list._scrollFrame = raf(() => {
      list._scrollFrame = null;
      if (view === v) list.scrollTop = list.scrollHeight;
    });
  }
  function sideMessage(v, role, text, streaming = false) {
    if (view !== v) return null;
    const list = $('Messages');
    const empty = list.querySelector('.ba-rp-empty');
    if (empty) empty.remove();
    const node = document.createElement('div');
    node.dataset.role = role;
    if (role === 'assistant' && typeof page?.renderRich === 'function') {
      const md = document.createElement('div');
      md.className = `ba-markdown${streaming ? ' ba-markdown--streaming' : ''}`;
      if (streaming) {
        md.textContent = text || '';
      } else {
        const rendered = page.renderRich(text || '');
        md._renderedHtml = rendered;
        md.innerHTML = rendered;
      }
      node.append(md);
    } else {
      node.textContent = text || '';
    }
    list.append(node);
    scrollSideEnd(v);
    return node;
  }
  function setAssistantContent(v, node, text, streaming = false) {
    if (view !== v || !node) return;
    if (typeof page?.renderRich === 'function') {
      let md = node.querySelector('.ba-markdown');
      if (!md) {
        md = document.createElement('div');
        md.className = 'ba-markdown';
        node.replaceChildren(md);
      }
      if (streaming) {
        // Streaming deltas arrive many times per second; keep the bubble as
        // plain text until the completed message is rendered once as Markdown.
        md.classList.add('ba-markdown--streaming');
        if (md.textContent !== (text || '')) md.textContent = text || '';
        md._renderedHtml = null;
      } else {
        md.classList.remove('ba-markdown--streaming');
        const rendered = page.renderRich(text || '');
        if (md._renderedHtml !== rendered) {
          md._renderedHtml = rendered;
          md.innerHTML = rendered;
        }
      }
    } else {
      node.textContent = text || '';
    }
  }
  function chatControls(v) {
    if (!v || view !== v || active !== 'chat') return;
    $('Send').disabled = !v.ready || v.pending || !!v.requestId;
    $('Stop').hidden = !v.requestId;
    $('Stop').disabled = !!v.pending;
  }
  function sideStatus(v, state) {
    if (view !== v) return;
    const labels = { failed: '侧聊运行失败', interrupted: '侧聊运行已中断', cancelled: '侧聊运行已取消' };
    if (state !== 'running') {
      v.requestId = null;
      v.echo = null;
      v.answer = null;
      v.answerText = '';
      clearTimeout(v.poll);
      if (v.approvals.length || v.inputs.length) {
        v.approvals = [];
        v.inputs = [];
        renderSidePending(v);
      }
    }
    if (state !== 'running') $('RunStatus').textContent = labels[state] ? t(labels[state]) : '';
    chatControls(v);
    busy();
  }
  function sideQuestionTitle(question) {
    const raw = String(question?.header || question?.question || '').split('\n')[0];
    const title = Array.from(raw.replace(/[：:]/g, '')).slice(0, 80).join('').trim();
    return title || '问题';
  }
  function renderSidePending(v) {
    if (view !== v) return;
    const host = $('Pending');
    const signature = JSON.stringify([v.approvals || [], v.inputs || []]);
    if (host._baPendingSignature === signature) return;
    host._baPendingSignature = signature;
    host.replaceChildren();
    for (const item of v.approvals || []) host.append(sideApprovalCard(v, item));
    for (const item of v.inputs || []) host.append(sideInputCard(v, item));
  }
  function sideApprovalCard(v, item) {
    const card = document.createElement('article');
    card.className = 'ba-rp-card';
    const header = document.createElement('header');
    const title = document.createElement('strong');
    title.textContent = item.capability || t('本机审批');
    const tag = document.createElement('span');
    tag.className = 'ba-rp-tag';
    tag.textContent = t('等待审批');
    header.append(title, tag);
    const summary = document.createElement('pre');
    summary.textContent = item.summary || '';
    const actions = document.createElement('div');
    actions.className = 'ba-rp-card__actions';
    const decide = allow => {
      task(async current => {
        if (current !== v || current.side !== v.side) return;
        await api(current, `${current.side}/pending/${enc(item.approvalId)}/approval`, { allow });
        current.approvals = current.approvals.filter(entry => entry.approvalId !== item.approvalId);
        renderSidePending(current);
        if (!current.approvals.length && !current.inputs.length) $('RunStatus').textContent = '';
      });
    };
    const allowButton = row(t('允许'), () => decide(true));
    allowButton.className = 'blora-button';
    allowButton.dataset.variant = 'primary';
    const denyButton = row(t('拒绝'), () => decide(false));
    denyButton.className = 'blora-button';
    denyButton.dataset.variant = 'outline';
    actions.append(allowButton, denyButton);
    card.append(header, summary, actions);
    return card;
  }
  function sideInputCard(v, item) {
    const card = document.createElement('article');
    card.className = 'ba-rp-card';
    const header = document.createElement('header');
    const title = document.createElement('strong');
    title.textContent = t('侧聊提问');
    const tag = document.createElement('span');
    tag.className = 'ba-rp-tag';
    tag.textContent = t('等待回答');
    header.append(title, tag);
    card.append(header);
    const questions = Array.isArray(item.questions) && item.questions.length
      ? item.questions
      : [{
        id: 'legacy',
        kind: (item.options || []).length ? 'single' : 'text',
        question: item.question || '',
        options: (item.options || []).map(label => ({ label, other: false })),
      }];
    const readers = [];
    questions.forEach((question, index) => {
      const wrap = document.createElement('div');
      wrap.className = 'ba-rp-question';
      const label = document.createElement('p');
      label.textContent = `${questions.length > 1 ? `${index + 1}. ` : ''}${question.question || ''}`;
      wrap.append(label);
      const kind = String(question.kind || 'text');
      if (kind === 'text' || kind === 'folder' || kind === 'file') {
        const input = document.createElement('input');
        input.className = 'ba-rp-input';
        input.type = 'text';
        input.placeholder = kind === 'folder'
          ? t('工作区内的文件夹路径')
          : kind === 'file' ? t('工作区内的文件路径') : t('请输入回答');
        wrap.append(input);
        readers.push({ kind, read: () => input.value.trim() });
      } else {
        const options = Array.isArray(question.options) && question.options.length
          ? question.options
          : (kind === 'boolean' ? [{ label: '是' }, { label: '否' }, { label: '其他', other: true }] : []);
        const choices = [];
        const inputType = kind === 'multi' ? 'checkbox' : 'radio';
        const name = `ba-rp-side-${item.inputRequestId}-${index}`;
        for (const option of options) {
          const choice = option && typeof option === 'object' ? option : { label: String(option ?? '') };
          const labelText = String(choice.label || '');
          const value = choice.other ? '__other__' : labelText;
          const choiceRow = document.createElement('label');
          choiceRow.className = 'ba-rp-choice';
          const input = document.createElement('input');
          input.type = inputType;
          input.name = name;
          input.value = value;
          const text = document.createElement('span');
          text.textContent = labelText;
          choiceRow.append(input, text);
          if (choice.description) {
            const description = document.createElement('small');
            description.textContent = String(choice.description);
            choiceRow.append(description);
          }
          wrap.append(choiceRow);
          let otherInput = null;
          if (choice.other) {
            otherInput = document.createElement('input');
            otherInput.className = 'ba-rp-input';
            otherInput.type = 'text';
            otherInput.placeholder = t('请输入“其他”内容');
            wrap.append(otherInput);
          }
          choices.push({ input, otherInput, other: !!choice.other, value });
        }
        readers.push({
          kind,
          read: () => {
            if (kind === 'multi') {
              const selected = choices
                .filter(choice => choice.input.checked && !choice.other)
                .map(choice => choice.value)
                .filter(Boolean);
              const otherChoice = choices.find(choice => choice.other && choice.input.checked);
              if (otherChoice) {
                const other = String(otherChoice.otherInput?.value || '').trim();
                if (!other) return { error: t('请填写“其他”内容') };
                selected.push(other);
              }
              return { value: selected.join(', ') };
            }
            const checked = choices.find(choice => choice.input.checked);
            if (!checked) return { value: '' };
            if (checked.other) {
              const other = String(checked.otherInput?.value || '').trim();
              return other ? { value: other } : { error: t('请填写“其他”内容') };
            }
            return { value: checked.value };
          },
        });
      }
      card.append(wrap);
    });
    const compose = () => {
      const lines = [];
      for (let index = 0; index < readers.length; index += 1) {
        const entry = readers[index];
        let result;
        if (typeof entry.read === 'function') {
          const raw = entry.read();
          result = typeof raw === 'string' ? { value: raw } : raw || { value: '' };
        } else {
          result = { value: '' };
        }
        if (result.error) return { error: result.error, index };
        if (!result.value) return { error: t('请回答每一道题'), index };
        lines.push(`${index + 1}. ${sideQuestionTitle(questions[index])}：${result.value}`);
      }
      return { answer: lines.join('\n') };
    };
    const actions = document.createElement('div');
    actions.className = 'ba-rp-card__actions';
    const submit = row(t('回答'), () => {
      const composed = compose();
      if (composed.error) { hint(composed.error); return; }
      task(async current => {
        if (current !== v || current.side !== v.side) return;
        await api(current, `${current.side}/pending/${enc(item.inputRequestId)}/input`, { answer: composed.answer });
        current.inputs = current.inputs.filter(entry => entry.inputRequestId !== item.inputRequestId);
        renderSidePending(current);
        if (!current.approvals.length && !current.inputs.length) $('RunStatus').textContent = '';
      });
    });
    submit.className = 'blora-button';
    submit.dataset.variant = 'primary';
    actions.append(submit);
    card.append(actions);
    return card;
  }
  async function refreshSidePending(v) {
    if (view !== v || !v.side) return;
    if (v.pendingRefresh) return v.pendingRefresh;
    const request = (async () => {
      try {
        const data = await api(v, `${v.side}/pending`);
        if (view !== v) return;
        v.approvals = Array.isArray(data.approvals) ? data.approvals : [];
        v.inputs = Array.isArray(data.inputs) ? data.inputs : [];
        renderSidePending(v);
      } catch (_) { /* stream events and the run monitor retry pending state. */ }
    })().finally(() => { if (v.pendingRefresh === request) v.pendingRefresh = null; });
    v.pendingRefresh = request;
    return request;
  }
  function sideEvent(v, frame) {
    if (view !== v || !frame) return;
    const canonical = frame.event || frame;
    const sequence = Number(frame.sequence || canonical.sequence || 0);
    if (frame.kind === 'run.event' || canonical.type) {
      if (sequence && sequence <= v.after) return;
      if (sequence) v.after = sequence;
    }
    if (v.requestId && frame.requestId && frame.requestId !== v.requestId) return;
    if (frame.kind === 'run.status') {
      if (frame.status === 'running') {
        v.requestId = frame.requestId || v.requestId;
        if (v.requestId) sideMonitor(v);
      }
      sideStatus(v, frame.status);
      return;
    }
    const type = canonical.type || frame.kind;
    if (type === 'approval.requested') $('RunStatus').textContent = t('等待审批');
    if (type === 'approval.resolved') $('RunStatus').textContent = '';
    if (['approval.requested', 'approval.resolved', 'input.requested', 'input.resolved'].includes(type)) {
      refreshSidePending(v);
    }
    const text = canonical.payload?.text;
    if (typeof text !== 'string') return;
    if (type === 'user.input') {
      if (text !== v.echo) sideMessage(v, 'user', text);
      v.echo = v.answer = null;
    } else if (type === 'assistant.delta') {
      v.answer ||= sideMessage(v, 'assistant', '', true);
      v.answerText = (v.answerText || '') + text;
      setAssistantContent(v, v.answer, v.answerText, true);
      scrollSideEnd(v);
    } else if (type === 'assistant.message.completed') {
      if (v.answer) {
        setAssistantContent(v, v.answer, text, false);
      } else {
        const last = $('Messages').lastElementChild;
        if (last?.dataset.role === 'assistant' && last.textContent.trim() === text.trim()) {
          setAssistantContent(v, last, text, false);
        } else if (text.trim()) {
          sideMessage(v, 'assistant', text);
        }
      }
      v.answer = null;
      v.answerText = '';
      scrollSideEnd(v);
    }
  }
  async function sideStream(v) {
    if (view !== v || !v.side) return;
    const signal = v.abort.signal;
    try {
      const response = await fetch(`/api/connectors${v.side}/events?after=${v.after}`, {
        credentials: 'same-origin', headers: { Accept: 'text/event-stream' }, signal,
      });
      if (!response.ok) throw new Error();
      if (view !== v || signal.aborted) return;
      if (v.retry) hint();
      v.retry = null;
      await page.readLocalEvents(response, signal, frame => sideEvent(v, frame));
    } catch (_) { /* EOF and transport errors resume from the same cursor. */ }
    if (view !== v || signal.aborted) return;
    hint(t('侧聊连接中断，正在重连…'));
    v.retry = setTimeout(() => {
      v.retry = null;
      if (view === v) sideStream(v);
    }, 3000);
  }
  function sideMonitor(v) {
    clearTimeout(v.poll);
    const id = v.requestId;
    if (!id) return;
    v.poll = setTimeout(async () => {
      try {
        const run = await api(v, `${v.side}/runs/${enc(id)}/status`);
        if (view !== v || id !== v.requestId) return;
        // A missed terminal control frame has no cursor. Recover the final history.
        if (run.status !== 'running') {
          if (active === 'chat') refresh();
          return;
        }
      } catch (_) { /* retry while the run is live */ }
      if (view === v && id === v.requestId) sideMonitor(v);
    }, 5000);
  }
  function newRequestId() {
    try {
      if (globalThis.crypto?.randomUUID) return `req_${crypto.randomUUID()}`;
    } catch (_) {}
    return `req_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`;
  }
  async function history(v) {
    if (view !== v) return;
    const threads = await api(v, `/threads?kind=side&parentThreadId=${enc(session.threadId)}`);
    if (view !== v) return;
    const thread = Array.isArray(threads) ? threads[0] : null;
    if (thread?.id) {
      v.side = `/threads/${enc(thread.id)}`;
      const data = await api(v, v.side);
      if (view !== v) return;
      if (data.workspaceId && session?.workspaceId && data.workspaceId !== session.workspaceId) {
        throw new Error(t('侧聊工作区不匹配'));
      }
      for (const item of data.messages || []) {
        if (['user', 'assistant'].includes(item.role) && item.content) sideMessage(v, item.role, item.content);
      }
      v.after = Number(data.connectorSequence || 0);
      if (data.latestRun?.status === 'running') {
        v.requestId = data.latestRun.request_id || data.latestRun.requestId || null;
        const last = $('Messages').lastElementChild;
        if (last?.dataset.role === 'assistant') {
          v.answer = last;
          v.answerText = last.textContent || '';
        }
        if (v.requestId) sideMonitor(v);
        refreshSidePending(v);
      }
      sideStatus(v, data.latestRun?.status);
      sideStream(v);
    } else {
      const empty = document.createElement('p');
      empty.className = 'ba-rp-empty';
      empty.textContent = t('发送消息开始侧聊');
      $('Messages').append(empty);
    }
    v.ready = true;
    chatControls(v);
  }
  $('Form').onsubmit = e => {
    e.preventDefault();
    const v = view;
    const prompt = $('Prompt').value.trim();
    if (!connector || !v || active !== 'chat' || !prompt || !v.ready || v.pending || v.requestId) return;
    const ownerConnector = connector;
    const ownerSession = session;
    return task(async current => {
      if (current !== v || active !== 'chat') return;
      $('Send').disabled = true;
      if (!current.side) {
        const data = await api(current, `/${enc(ownerConnector.id)}/sessions`, {
          kind: 'side',
          parentThreadId: ownerSession.threadId,
          workspaceId: ownerSession.workspaceId,
          mode: 'code',
          title: '侧边对话',
        });
        if (view !== current) return;
        current.side = `/threads/${enc(data.id)}`;
        current.after = 0;
        sideStream(current);
      }
      const requestId = newRequestId();
      current.requestId = requestId;
      current.echo = prompt;
      current.answer = null;
      current.answerText = '';
      current.approvals = [];
      current.inputs = [];
      renderSidePending(current);
      const node = sideMessage(current, 'user', prompt);
      $('RunStatus').textContent = '';
      try {
        const run = await api(current, `${current.side}/runs`, { prompt, requestId });
        if (view !== current) return;
        if ($('Prompt').value.trim() === prompt) $('Prompt').value = '';
        if (current.requestId === requestId) {
          if (run.status === 'running') sideMonitor(current);
          else sideStatus(current, run.status);
          chatControls(current);
        }
      } catch (error) {
        if (view === current) { node?.remove(); sideStatus(current, 'failed'); }
        throw error;
      }
    });
  };
  $('Stop').onclick = () => {
    const v = view;
    if (!v?.side || !v.requestId || active !== 'chat') return;
    return task(async current => {
      if (current !== v || !current.requestId) return;
      await api(current, `${current.side}/runs/${enc(current.requestId)}/cancel`, {});
      if (view !== current) return;
      sideStatus(current, 'cancelled');
    });
  };
  $('Prompt').onkeydown = e => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      $('Form').requestSubmit();
    }
  };

  async function artifacts(v) {
    const response = await fetch(`/api/artifacts?session=${enc(session.daemonSessionId)}`, {
      credentials: 'same-origin',
      signal: v.abort.signal,
    });
    const result = await response.json().catch(() => ({}));
    v.abort.signal.throwIfAborted();
    if (!response.ok) throw new Error(result.error || t('读取产物失败'));
    const list = $('ArtifactList');
    list.replaceChildren();
    const items = Array.isArray(result.artifacts) ? result.artifacts : [];
    if (!items.length) {
      const empty = document.createElement('p');
      empty.className = 'ba-rp-empty';
      empty.textContent = t('暂无产物');
      list.append(empty);
      return;
    }
    for (const item of items) {
      const card = document.createElement('article');
      card.className = 'ba-rp-artifact';
      const head = document.createElement('div');
      head.className = 'ba-rp-artifact__head';
      const title = document.createElement('strong');
      title.textContent = item.title || item.path || item.id || t('未命名产物');
      const kind = document.createElement('span');
      kind.className = 'ba-rp-artifact__kind';
      kind.textContent = item.kind || 'artifact';
      head.append(title, kind);
      card.append(head);
      if (item.path) {
        const path = document.createElement('bdi');
        path.className = 'ba-rp-artifact__path';
        path.textContent = item.path;
        path.title = item.path;
        card.append(path);
      }
      if (item.content) {
        const preview = document.createElement('pre');
        preview.className = 'ba-rp-artifact__preview';
        preview.textContent = item.content;
        card.append(preview);
      }
      if (item.open_path) {
        const button = row(t('打开'), () => openArtifact(item.open_path));
        button.className = 'ba-rp-artifact__open';
        card.append(button);
      }
      list.append(card);
    }
  }

  async function openArtifact(path) {
    try {
      await desktopInvoke('open_artifact', { path });
    } catch (error) {
      hint(error?.message || error || t('打开产物失败'));
    }
  }

  toggleButton.onclick = toggle;
  $('Close').onclick = close;
  $('Remove').onclick = removeTab;
  $('Refresh').onclick = refresh;
  $('Add').onchange = e => { open(e.target.value); e.target.value = ''; };
  document.addEventListener('keydown', e => {
    if ($('Shell')?.contains?.(e.target)) return;
    if (!connector || e.isComposing || e.altKey || e.metaKey) return;
    const key = e.key.toLowerCase();
    if (e.ctrlKey && key === 'i') { e.preventDefault(); toggle(); return; }
    if (panel.hidden || !panel.contains(e.target)) return;
    if (e.ctrlKey && key === 'w') removeTab();
    else if (e.ctrlKey && key === 'g') toggleButton.focus();
    else if (e.ctrlKey && key === 'c' && active === 'chat' && view?.requestId
      && !window.getSelection().toString() && e.target.selectionStart === e.target.selectionEnd) $('Stop').click();
    else if (key === 'escape') close();
    else if (key === 'tab' && (e.ctrlKey || $('Tabs').contains(e.target)) && tabs.size > 1) {
      const list = [...tabs];
      open(list[(list.indexOf(active) + (e.shiftKey ? -1 : 1) + list.length) % list.length]);
      $(`Tab-${active}`).focus();
    } else return;
    e.preventDefault();
  });
  window.addEventListener('beforeunload', e => {
    if (dirty() || drafts.size) { e.preventDefault(); e.returnValue = ''; }
  });
  window.BaRightPanel = { sync, open, close, toggle, refresh, openFile };
})();
