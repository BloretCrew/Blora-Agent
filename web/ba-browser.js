(function () {
  'use strict';

  const tr = (value) => (typeof window.t === 'function' ? window.t(value) : value);
  const geo = window.BaBrowserGeometry;
  const enc = encodeURIComponent;
  const HANDLES = ['nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'];
  const VIEWPORTS = [
    { label: '1280 × 800', width: 1280, height: 800 },
    { label: '1440 × 900', width: 1440, height: 900 },
    { label: '768 × 1024', width: 768, height: 1024 },
    { label: '390 × 844', width: 390, height: 844, mobile: true },
  ];
  const STATUS_LABEL = {
    draft: '草稿', sent: '已发送', applied: '已应用', rejected: '已拒绝', stale: '失效', reverted: '已撤销',
  };
  const KIND_LABEL = {
    navigate: '导航', click: '点击', dblclick: '双击', type: '输入', key: '按键', scroll: '滚动',
    select: '选择', edit: '编辑', dialog: '对话框', point: '指向', drag: '拖动', hover: '悬停',
  };

  let ctx = null;
  let root = null;
  let ws = null;
  let destroyed = false;
  let reconnectTimer = null;
  let reqSeq = 1;
  const pending = new Map();
  let state = { status: 'idle', url: '', title: '', viewport: { width: 1280, height: 800 } };
  let ops = [];
  let trace = [];
  let diagnostics = { logs: [], network: [], failures: [], performance: null, epoch: 0 };
  let consoleFilter = 'all';
  let editScope = 'all';
  let diagnosticsTimer = null;
  let selection = null;
  let multiSelection = [];
  let hover = null;
  let mode = 'browse';
  let fit = 1;
  let frameBitmap = null;
  let lastFrame = null;
  let frameDecodeToken = 0;
  let drag = null;
  let ghostRect = null;
  let selectionRect = null;
  let composing = false;
  let hoverSeq = 0;
  let hoverTimer = null;
  let pointerHideTimer = null;
  let bannerHideTimer = null;
  let toastTimer = null;
  let dockTab = 'changes';
  let inspectorTab = 'style';
  let showAgentPointer = true;
  let autoSend = false;
  let recording = true;
  let liveTrace = false;
  let busy = false;
  let resizeObserver = null;
  let lastMouseSend = 0;
  let mouseButtons = 0;
  let mousePos = { x: 0, y: 0 };
  let redoStack = [];
  let lastDiagUrl = '';
  let el = {};

  function h(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = tr(text);
    return node;
  }

  function icon(name, size = 16) {
    const span = document.createElement('span');
    span.setAttribute('data-fluent-icon', name);
    span.setAttribute('data-fluent-size', String(size));
    span.setAttribute('aria-hidden', 'true');
    return span;
  }

  function button(label, title, onClick, className = '') {
    const node = document.createElement('button');
    node.type = 'button';
    node.className = `ba-br-btn ${className}`.trim();
    node.title = tr(title || label);
    node.setAttribute('aria-label', tr(title || label));
    node.textContent = tr(label);
    if (onClick) node.onclick = onClick;
    return node;
  }

  function iconButton(name, title, onClick, className = '') {
    const node = button('', title, onClick, className);
    node.replaceChildren(icon(name));
    return node;
  }

  function sid() {
    return ctx?.session?.daemonSessionId || ctx?.session?.threadId || '';
  }

  function send(type, payload = {}) {
    return new Promise((resolve, reject) => {
      if (!ws || ws.readyState !== 1) {
        reject(new Error('浏览器尚未连接'));
        return;
      }
      const id = reqSeq++;
      pending.set(id, { resolve, reject });
      try {
        ws.send(JSON.stringify({ id, type, ...payload }));
      } catch (error) {
        pending.delete(id);
        reject(error);
      }
    });
  }

  function build() {
    root.replaceChildren();
    root.className = 'ba-rp-browser';
    const wrap = h('div', 'ba-br');
    el.wrap = wrap;

    el.tabBar = h('div', 'ba-br-tabbar');
    el.tabBar.setAttribute('role', 'tablist');
    el.tabBar.setAttribute('aria-label', '浏览器标签页');
    const toolbar = h('div', 'ba-br-toolbar');
    el.back = iconButton('arrow-left-16-regular', '后退', () => command('back'));
    el.forward = iconButton('arrow-right-16-regular', '前进', () => command('forward'));
    el.reload = iconButton('arrow-clockwise-16-regular', '刷新', () => command('reload'));
    el.urlForm = h('form', 'ba-br-url-form');
    el.urlInput = h('input', 'ba-br-url');
    el.urlInput.type = 'text';
    el.urlInput.placeholder = 'http://localhost:5173';
    el.urlInput.setAttribute('aria-label', '页面地址');
    el.urlInput.spellcheck = false;
    const go = h('button', 'ba-br-go', '打开');
    go.type = 'submit';
    el.urlForm.append(el.urlInput, go);
    el.urlForm.onsubmit = event => {
      event.preventDefault();
      const raw = el.urlInput.value.trim();
      if (!raw) return;
      const url = /^[a-z]+:\/\//i.test(raw) ? raw : `http://${raw}`;
      navigate(url);
    };
    el.viewport = h('select', 'ba-br-viewport');
    el.viewport.setAttribute('aria-label', '视口');
    for (const preset of VIEWPORTS) {
      const option = h('option', '', preset.label);
      option.value = `${preset.width}x${preset.height}`;
      el.viewport.append(option);
    }
    el.viewport.onchange = () => {
      const [width, height] = el.viewport.value.split('x').map(Number);
      const preset = VIEWPORTS.find(item => item.width === width && item.height === height);
      send('viewport', { width, height, device_scale: 1, mobile: !!preset?.mobile })
        .then(() => send('edit.reapply'))
        .catch(showError);
    };
    el.expand = iconButton('full-screen-maximize-16-regular', '展开/还原', toggleFocus);
    const navGroup = h('div', 'ba-br-group');
    navGroup.append(el.back, el.forward, el.reload, el.urlForm, el.viewport, el.expand);

    const modeGroup = h('div', 'ba-br-modes');
    el.modeButtons = {};
    for (const [id, label, hint] of [['browse', '浏览', '浏览模式（H）'], ['select', '选择', '选择元素（V）'], ['text', '文本', '编辑文本（T）']]) {
      const b = button(label, hint, () => setMode(id));
      b.dataset.mode = id;
      el.modeButtons[id] = b;
      modeGroup.append(b);
    }
    el.undo = iconButton('arrow-undo-16-regular', '撤销', undoLast);
    el.redo = iconButton('arrow-redo-16-regular', '重做', redoLast);
    el.send = button('发送给 Agent', '发送修改', () => openSendSheet(), 'ba-br-send');
    el.pointerToggle = button('指针', '显示 Agent 指针', () => {
      showAgentPointer = !showAgentPointer;
      el.pointerToggle.setAttribute('aria-pressed', String(showAgentPointer));
      if (!showAgentPointer) el.agentPointer.hidden = true;
    });
    el.pointerToggle.setAttribute('aria-pressed', 'true');
    const actionGroup = h('div', 'ba-br-group ba-br-actions');
    actionGroup.append(modeGroup, el.undo, el.redo, el.pointerToggle, el.send);
    toolbar.append(navGroup, actionGroup);

    const main = h('div', 'ba-br-main');
    const stage = h('div', 'ba-br-stage');
    el.stage = stage;
    el.stageReadout = h('div', 'ba-br-readout');
    el.stageReadout.hidden = true;
    el.surface = h('div', 'ba-br-surface');
    el.canvas = h('canvas', 'ba-br-frame');
    el.overlay = h('div', 'ba-br-overlay');
    el.multiLayer = h('div', 'ba-br-multi');
    el.hover = h('div', 'ba-br-hover');
    el.selection = h('div', 'ba-br-selection');
    el.selectionLabel = h('div', 'ba-br-selection-label');
    el.dimension = h('div', 'ba-br-dimension');
    el.selection.append(el.selectionLabel, el.dimension);
    el.handles = {};
    for (const handle of HANDLES) {
      const node = h('div', `ba-br-handle ba-br-handle--${handle}`);
      node.dataset.handle = handle;
      el.handles[handle] = node;
      el.selection.append(node);
    }
    el.agentPointer = h('div', 'ba-br-agent-pointer');
    el.agentPointer.hidden = true;
    el.agentPointerLabel = h('span', 'ba-br-agent-pointer-label');
    el.agentPointer.append(el.agentPointerLabel);
    el.overlay.append(el.multiLayer, el.hover, el.selection, el.agentPointer);
    el.surface.append(el.canvas, el.overlay);
    el.empty = h('div', 'ba-br-empty');
    const emptyTitle = h('strong', '', '在会话中打开网页');
    const emptyForm = h('form', 'ba-br-empty-form');
    el.emptyInput = h('input', 'ba-br-url');
    el.emptyInput.placeholder = 'http://localhost:5173';
    el.emptyInput.setAttribute('aria-label', '页面地址');
    const emptyGo = h('button', 'ba-br-go', '打开');
    emptyGo.type = 'submit';
    emptyForm.append(el.emptyInput, emptyGo);
    emptyForm.onsubmit = event => {
      event.preventDefault();
      const raw = el.emptyInput.value.trim();
      if (raw) navigate(/^[a-z]+:\/\//i.test(raw) ? raw : `http://${raw}`);
    };
    const emptyHint = h('p', 'ba-br-muted', '本地地址仅在此会话中允许。密码等敏感输入会脱敏记录。');
    el.empty.append(emptyTitle, emptyForm, emptyHint);
    el.textEditor = h('textarea', 'ba-br-text-editor');
    el.textEditor.hidden = true;
    el.textEditor.setAttribute('aria-label', '编辑文本');
    el.keyboard = h('textarea', 'ba-br-keyboard');
    el.keyboard.setAttribute('aria-label', '页面键盘输入');
    el.keyboard.autocapitalize = 'off';
    el.keyboard.autocomplete = 'off';
    el.keyboard.spellcheck = false;
    el.banner = h('div', 'ba-br-agent-banner');
    el.banner.hidden = true;
    el.bannerText = h('span', 'ba-br-agent-banner-text');
    el.takeover = button('接管', '接管浏览器', takeover, 'ba-br-takeover');
    el.banner.append(el.bannerText, el.takeover);
    el.toast = h('div', 'ba-br-toast');
    el.toast.hidden = true;
    stage.append(el.surface, el.empty, el.textEditor, el.keyboard, el.banner, el.toast, el.stageReadout);

    const inspector = h('aside', 'ba-br-inspector');
    el.inspector = inspector;
    el.inspectorHead = h('div', 'ba-br-inspector-head');
    el.breadcrumb = h('div', 'ba-br-breadcrumb');
    const tabs = h('div', 'ba-br-tabs');
    el.inspectorTabs = {};
    for (const [id, label] of [['style', '样式'], ['element', '元素']]) {
      const b = button(label, label, () => { inspectorTab = id; renderInspector(); });
      b.dataset.tab = id;
      el.inspectorTabs[id] = b;
      tabs.append(b);
    }
    el.inspectorHead.append(el.breadcrumb, tabs);
    el.inspectorBody = h('div', 'ba-br-inspector-body');
    el.inspectorEmpty = h('div', 'ba-br-muted ba-br-inspector-empty', '在“选择”模式下点击页面元素。');
    inspector.append(el.inspectorHead, el.inspectorBody, el.inspectorEmpty);

    const dock = h('div', 'ba-br-dock');
    const dockTabs = h('div', 'ba-br-dock-tabs');
    el.dockButtons = {};
    for (const [id, label] of [['changes', '修改'], ['trace', '操作记录'], ['console', '控制台']]) {
      const b = button(label, label, () => {
        dockTab = id;
        if (id === 'console') refreshDiagnostics();
        renderDock();
      });
      b.dataset.tab = id;
      el.dockButtons[id] = b;
      dockTabs.append(b);
    }
    el.recordToggle = button('暂停记录', '暂停记录人类操作', () => {
      recording = !recording;
      el.recordToggle.textContent = recording ? '暂停记录' : '继续记录';
      send('trace.set', { recording }).catch(showError);
    });
    el.clearTrace = button('清空', '清空操作记录', () => {
      if (confirm(tr('清空操作记录？'))) send('trace.clear').catch(showError);
    });
    el.liveToggle = button('实时注入', '把新的操作实时发送给 Agent', () => {
      liveTrace = !liveTrace;
      send('trace.live', { enabled: liveTrace }).then(() => {
        el.liveToggle.textContent = liveTrace ? '实时注入：开' : '实时注入';
        el.liveToggle.classList.toggle('is-active', liveTrace);
        el.liveToggle.setAttribute('aria-pressed', String(liveTrace));
      }).catch(error => {
        liveTrace = false;
        showError(error.message || '无法切换实时注入');
      });
    });
    el.liveToggle.hidden = true;
    el.liveToggle.setAttribute('aria-pressed', 'false');
    el.refreshDiag = button('刷新', '刷新诊断信息', () => refreshDiagnostics());
    el.refreshDiag.hidden = true;
    el.dockCount = h('span', 'ba-br-dock-count');
    const dockRight = h('div', 'ba-br-dock-right');
    dockRight.append(el.dockCount, el.refreshDiag, el.liveToggle, el.recordToggle, el.clearTrace);
    dockTabs.append(dockRight);
    el.dockBody = h('div', 'ba-br-dock-body');
    dock.append(dockTabs, el.dockBody);

    el.sheet = h('div', 'ba-br-send-sheet');
    el.sheet.hidden = true;

    main.append(stage, inspector);
    wrap.append(el.tabBar, toolbar, main, dock, el.sheet);
    root.append(wrap);

    el.canvas.addEventListener('pointerdown', onPointerDown);
    el.canvas.addEventListener('pointermove', onPointerMove);
    el.canvas.addEventListener('pointerup', onPointerUp);
    el.canvas.addEventListener('pointercancel', onPointerUp);
    el.canvas.addEventListener('wheel', onWheel, { passive: false });
    el.keyboard.addEventListener('keydown', onKeyDown);
    el.keyboard.addEventListener('keyup', onKeyUp);
    el.keyboard.addEventListener('compositionstart', () => { composing = true; });
    el.keyboard.addEventListener('compositionupdate', event => {
      if (!event.data) return;
      send('input.key', { kind: 'composition', key: '', text: event.data }).catch(() => {});
    });
    el.keyboard.addEventListener('compositionend', event => {
      composing = false;
      if (event.data) send('input.key', { kind: 'insert_text', key: '', text: event.data }).catch(() => {});
      el.keyboard.value = '';
    });
    el.keyboard.addEventListener('paste', event => {
      const text = event.clipboardData?.getData('text/plain') || '';
      if (!text) return;
      event.preventDefault();
      send('input.key', { kind: 'insert_text', key: '', text }).catch(() => {});
    });
    el.textEditor.addEventListener('keydown', onTextEditorKey);
    el.textEditor.addEventListener('blur', () => { /* explicit commit only */ });
    root.addEventListener('keydown', onPanelKey);
    setMode('browse');
    renderTabs();
    renderOverlay();
    renderDock();
    renderInspector();
  }

  function toggleFocus() {
    const on = !document.body.classList.contains('ba-br-focus');
    document.body.classList.toggle('ba-br-focus', on);
    el.expand.setAttribute('aria-pressed', String(on));
    requestAnimationFrame(() => { layout(); drawFrame(); });
  }

  function setMode(next) {
    mode = next;
    drag = null;
    ghostRect = null;
    for (const [id, b] of Object.entries(el.modeButtons || {})) {
      b.setAttribute('aria-pressed', String(id === mode));
      b.classList.toggle('is-active', id === mode);
    }
    if (el.canvas) el.canvas.style.cursor = mode === 'browse' ? 'default' : 'crosshair';
    if (el.textEditor) el.textEditor.hidden = true;
    renderOverlay();
  }

  function connect() {
    if (destroyed || !ctx) return;
    const session = sid();
    if (!session) {
      showError('请先打开本机会话');
      return;
    }
    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    const socket = new WebSocket(`${proto}://${location.host}/api/sessions/${enc(session)}/browser/ws`);
    socket.binaryType = 'arraybuffer';
    ws = socket;
    socket.onopen = () => {
      if (destroyed || ws !== socket) return;
      setStatus('已连接');
      send('attach').catch(() => {});
      refreshDiagnostics();
    };
    socket.onmessage = event => {
      if (destroyed || ws !== socket) return;
      if (event.data instanceof ArrayBuffer) {
        handleFrame(event.data);
        return;
      }
      let message = null;
      try { message = JSON.parse(event.data); } catch (_) { return; }
      handleMessage(message);
    };
    socket.onclose = () => {
      if (destroyed || ws !== socket) return;
      ws = null;
      setStatus('重连中…');
      reconnectTimer = setTimeout(connect, 1500);
    };
    socket.onerror = () => setStatus('连接错误');
  }

  function handleMessage(message) {
    if (message.id != null && pending.has(message.id)) {
      const entry = pending.get(message.id);
      pending.delete(message.id);
      if (message.ok) entry.resolve(message.data);
      else entry.reject(new Error(message.error || '浏览器命令失败'));
      return;
    }
    switch (message.type) {
      case 'state':
        updateState(message.state || {});
        break;
      case 'edits':
        if (Array.isArray(message.ops)) {
          ops = message.ops;
          trace = Array.isArray(message.trace) ? message.trace : trace;
        } else if (message.data) {
          ops = message.data.all || [...(message.data.pending || []), ...(message.data.sent || [])];
          trace = message.data.trace || [];
          if (message.data.recording != null) recording = message.data.recording;
        }
        renderDock();
        break;
      case 'activity':
        handleActivity(message);
        break;
      case 'dialog':
        handleDialog(message);
        break;
      case 'diagnostic':
        handleDiagnostic(message.entry || {});
        break;
      case 'error':
        showError(message.message || '浏览器错误');
        break;
      default:
        break;
    }
  }

  function updateState(next) {
    const previousUrl = state.url;
    state = { ...state, ...next };
    busy = !!state.agent_busy;
    if (document.activeElement !== el.urlInput && state.url) el.urlInput.value = state.url;
    if (state.viewport) {
      const key = `${state.viewport.width}x${state.viewport.height}`;
      if ([...el.viewport.options].some(option => option.value === key)) el.viewport.value = key;
    }
    el.empty.hidden = !!state.url && state.status !== 'idle';
    renderTabs();
    if (state.url && state.url !== lastDiagUrl) {
      lastDiagUrl = state.url;
      scheduleDiagnosticsRefresh();
    } else if (state.url && state.url !== previousUrl) {
      scheduleDiagnosticsRefresh();
    }
    setStatus(state.status === 'ready' ? '就绪' : state.status === 'navigating' ? '加载中…' : state.status === 'starting' ? '启动浏览器…' : state.status === 'crashed' ? '浏览器异常' : state.status === 'closed' ? '已关闭' : '');
    layout();
    if (state.agent_busy) {
      el.banner.hidden = false;
      el.bannerText.textContent = 'Agent 正在操作浏览器…';
    } else if (el.bannerText.textContent === 'Agent 正在操作浏览器…') {
      el.banner.hidden = true;
    }
  }

  function setStatus(text) {
    if (!el.toast) return;
    if (!text) return;
    el.stage.dataset.status = text;
  }

  function showError(message) {
    if (!el.toast) return;
    el.toast.textContent = String(message || '');
    el.toast.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.toast.hidden = true; }, 4500);
  }

  function handleFrame(buffer) {
    if (buffer.byteLength < 5) return;
    const view = new DataView(buffer);
    const headerLength = view.getUint32(0, false);
    if (buffer.byteLength < 4 + headerLength) return;
    const headerText = new TextDecoder().decode(new Uint8Array(buffer, 4, headerLength));
    let header = {};
    try { header = JSON.parse(headerText); } catch (_) { return; }
    const jpeg = new Uint8Array(buffer, 4 + headerLength);
    const blob = new Blob([jpeg], { type: 'image/jpeg' });
    const token = ++frameDecodeToken;
    createImageBitmap(blob).then(bitmap => {
      if (destroyed || token !== frameDecodeToken) { bitmap.close?.(); return; }
      frameBitmap?.close?.();
      frameBitmap = bitmap;
      lastFrame = { width: header.width || bitmap.width, height: header.height || bitmap.height };
      drawFrame();
    }).catch(() => {});
  }

  function layout() {
    if (!el.stage || !el.surface) return;
    const vp = state.viewport || { width: 1280, height: 800 };
    fit = geo
      ? geo.fitScale(el.stage.clientWidth, el.stage.clientHeight, vp.width, vp.height, 20)
      : Math.max(0.15, Math.min((el.stage.clientWidth - 20) / vp.width, (el.stage.clientHeight - 20) / vp.height, 1.5));
    const cssW = Math.max(80, Math.round(vp.width * fit));
    const cssH = Math.max(60, Math.round(vp.height * fit));
    el.surface.style.width = `${cssW}px`;
    el.surface.style.height = `${cssH}px`;
    renderOverlay();
  }

  function drawFrame() {
    if (!frameBitmap || !el.canvas) return;
    if (el.canvas.width !== frameBitmap.width) el.canvas.width = frameBitmap.width;
    if (el.canvas.height !== frameBitmap.height) el.canvas.height = frameBitmap.height;
    const context = el.canvas.getContext('2d');
    if (!context) return;
    context.drawImage(frameBitmap, 0, 0);
  }

  function pageToSurface(rect) {
    return {
      left: rect.x * fit,
      top: rect.y * fit,
      width: rect.width * fit,
      height: rect.height * fit,
    };
  }

  function clientToPage(clientX, clientY) {
    const box = el.surface.getBoundingClientRect();
    return geo ? geo.toPage(clientX, clientY, box, fit) : { x: (clientX - box.left) / fit, y: (clientY - box.top) / fit };
  }

  function renderOverlay() {
    if (!el.selection) return;
    if (selection && selection.rect) selectionRect = { ...selection.rect };
    const rect = ghostRect || selectionRect;
    const showSelection = mode !== 'browse' && selection && rect;
    el.selection.hidden = !showSelection;
    if (showSelection) {
      const box = pageToSurface(rect);
      el.selection.style.left = `${box.left}px`;
      el.selection.style.top = `${box.top}px`;
      el.selection.style.width = `${box.width}px`;
      el.selection.style.height = `${box.height}px`;
      const tag = selection.tag || 'element';
      const cls = Array.isArray(selection.classes) && selection.classes.length ? `.${selection.classes[0]}` : '';
      el.selectionLabel.textContent = `${tag}${cls}`;
      el.dimension.textContent = `${Math.round(rect.width)} × ${Math.round(rect.height)}`;
      el.dimension.hidden = mode !== 'select' || !!drag;
      for (const handle of HANDLES) el.handles[handle].hidden = mode !== 'select';
    }
    if (el.multiLayer) {
      el.multiLayer.replaceChildren();
      if (mode === 'select' && multiSelection.length > 1) {
        for (const item of multiSelection) {
          if (!item.rect) continue;
          const box = pageToSurface(item.rect);
          const node = h('div', 'ba-br-multi-box');
          node.style.left = `${box.left}px`;
          node.style.top = `${box.top}px`;
          node.style.width = `${box.width}px`;
          node.style.height = `${box.height}px`;
          el.multiLayer.append(node);
        }
      }
    }
    const showHover = mode !== 'browse' && hover && hover.rect && !drag;
    el.hover.hidden = !showHover;
    if (showHover) {
      const box = pageToSurface(hover.rect);
      el.hover.style.left = `${box.left}px`;
      el.hover.style.top = `${box.top}px`;
      el.hover.style.width = `${box.width}px`;
      el.hover.style.height = `${box.height}px`;
      el.hover.textContent = hover.tag || '';
    }
  }

  function applySelection(descriptor, rect, keepMulti = false) {
    if (!keepMulti) multiSelection = [];
    if (!descriptor) {
      selection = null;
      selectionRect = null;
      renderOverlay();
      renderInspector();
      return;
    }
    selection = { ...descriptor, rect: rect || descriptor.rect };
    renderOverlay();
    renderInspector();
  }

  function onPointerDown(event) {
    if (event.button === 2) return;
    el.canvas.setPointerCapture?.(event.pointerId);
    const point = clientToPage(event.clientX, event.clientY);
    if (mode === 'browse') {
      if (busy) return;
      el.keyboard.focus({ preventScroll: true });
      mouseButtons = 1;
      mousePos = point;
      send('input.mouse', {
        kind: 'down', x: point.x, y: point.y, button: 'left', buttons: 1,
        click_count: event.detail || 1, modifiers: modifiersOf(event),
      }).catch(showError);
      return;
    }
    if (event.button !== 0) return;
    if (mode === 'select' && event.shiftKey) {
      send('select.pick', { x: point.x, y: point.y }).then(descriptor => {
        if (!descriptor || !descriptor.rect) return;
        const key = (descriptor.locator?.selectors || [])[0] || descriptor.eid || descriptor.tag;
        if (!multiSelection.some(item => ((item.locator?.selectors || [])[0] || item.eid) === key)) {
          multiSelection.push(descriptor);
        }
        if (!selection) applySelection(descriptor, descriptor.rect, true);
        renderOverlay();
        renderInspector();
      }).catch(showError);
      return;
    }
    if (selection && selection.rect) {
      const box = el.surface.getBoundingClientRect();
      const hit = handleAt(event.clientX, event.clientY);
      if (hit) {
        drag = {
          type: 'resize', handle: hit, startX: event.clientX, startY: event.clientY,
          startRect: { ...(selectionRect || selection.rect) }, descriptor: selection,
        };
        ghostRect = { ...drag.startRect };
        renderOverlay();
        return;
      }
      const inside = event.clientX >= box.left + selection.rect.x * fit
        && event.clientX <= box.left + (selection.rect.x + selection.rect.width) * fit
        && event.clientY >= box.top + selection.rect.y * fit
        && event.clientY <= box.top + (selection.rect.y + selection.rect.height) * fit;
      if (inside && mode === 'select') {
        drag = {
          type: 'move', startX: event.clientX, startY: event.clientY,
          startRect: { ...(selectionRect || selection.rect) }, descriptor: selection,
        };
        ghostRect = { ...drag.startRect };
        renderOverlay();
        return;
      }
    }
    pickAt(point, mode === 'text');
  }

  function handleAt(clientX, clientY) {
    if (!selection?.rect) return null;
    const box = el.surface.getBoundingClientRect();
    return geo ? geo.handleAt(clientX, clientY, selection.rect, fit, box) : null;
  }

  function onPointerMove(event) {
    const point = clientToPage(event.clientX, event.clientY);
    if (mode === 'browse') {
      if (busy) return;
      const now = performance.now();
      if (now - lastMouseSend < 16 && event.buttons === 0) return;
      lastMouseSend = now;
      mousePos = point;
      if (event.buttons) mouseButtons = event.buttons;
      send('input.mouse', {
        kind: 'move', x: point.x, y: point.y,
        button: event.buttons ? 'left' : 'none', buttons: event.buttons || 0,
        modifiers: modifiersOf(event),
      }).catch(() => {});
      return;
    }
    if (drag) {
      const dx = (event.clientX - drag.startX) / fit;
      const dy = (event.clientY - drag.startY) / fit;
      if (drag.type === 'move') {
        ghostRect = geo ? geo.moveRect(drag.startRect, dx, dy) : {
          x: drag.startRect.x + dx, y: drag.startRect.y + dy,
          width: drag.startRect.width, height: drag.startRect.height,
        };
        el.stageReadout.textContent = `${dx >= 0 ? '+' : ''}${Math.round(dx)}, ${dy >= 0 ? '+' : ''}${Math.round(dy)}`;
      } else {
        ghostRect = geo ? geo.resizeRect(drag.startRect, drag.handle, dx, dy) : { ...drag.startRect };
        el.stageReadout.textContent = `${Math.round(ghostRect.width)} × ${Math.round(ghostRect.height)}`;
      }
      el.stageReadout.hidden = false;
      renderOverlay();
      return;
    }
    scheduleHover(point);
  }

  function onPointerUp(event) {
    if (mode === 'browse') {
      if (busy) return;
      const point = clientToPage(event.clientX, event.clientY);
      mouseButtons = 0;
      send('input.mouse', {
        kind: 'up', x: point.x, y: point.y, button: 'left', buttons: 0,
        click_count: event.detail || 1, modifiers: modifiersOf(event),
      }).catch(showError);
      return;
    }
    if (!drag) return;
    const finished = drag;
    drag = null;
    el.stageReadout.hidden = true;
    const dx = (event.clientX - finished.startX) / fit;
    const dy = (event.clientY - finished.startY) / fit;
    const rect = ghostRect || finished.startRect;
    if (finished.type === 'move') {
      if (Math.abs(dx) < 1 && Math.abs(dy) < 1) { ghostRect = null; renderOverlay(); return; }
      commitOp('element.move', { dx: Math.round(dx), dy: Math.round(dy) }, rect);
    } else {
      const changed = Math.abs(rect.width - finished.startRect.width) > 1 || Math.abs(rect.height - finished.startRect.height) > 1;
      if (!changed) { ghostRect = null; renderOverlay(); return; }
      const base = parseTranslate(finished.descriptor?.computed?.translate);
      const data = { width: Math.round(rect.width), height: Math.round(rect.height) };
      if (finished.handle.includes('w')) data.translateX = base[0] + Math.round(rect.x - finished.startRect.x);
      if (finished.handle.includes('n')) data.translateY = base[1] + Math.round(rect.y - finished.startRect.y);
      commitOp('element.resize', data, rect);
    }
  }

  function parseTranslate(value) {
    if (!value || value === 'none') return [0, 0];
    const parts = String(value).trim().split(/\s+/);
    const x = parseFloat(parts[0]) || 0;
    const y = parseFloat(parts[1] ?? parts[0]) || 0;
    return [x, y];
  }

  function commitOp(kind, data, rect) {
    if (!selection?.locator) return;
    let scopedData = data;
    if (editScope === 'current') {
      scopedData = { ...data, scope: 'current', viewport_width: state.viewport?.width, viewport_height: state.viewport?.height };
    } else if (editScope === 'mobile') {
      scopedData = { ...data, scope: 'max', max_width: 767 };
    } else if (editScope === 'tablet') {
      scopedData = { ...data, scope: 'range', min_width: 768, max_width: 1024 };
    } else if (editScope === 'desktop') {
      scopedData = { ...data, scope: 'min', min_width: 1025 };
    }
    const op = {
      id: '', kind, target: selection.locator, data: scopedData,
      actor: 'human', status: 'draft', before: null, after: null,
      source_hint: selection.source_hint || null,
    };
    const pendingRect = rect || ghostRect || selection.rect;
    send('edit.commit', { op }).then(result => {
      if (result?.stale) {
        showError(result.error || '元素已变化，修改未应用');
        ghostRect = null;
        renderOverlay();
        return;
      }
      if (selection) selection.rect = { ...pendingRect };
      ghostRect = null;
      renderOverlay();
      renderInspector();
      if (selection && selection.rect) {
        const center = { x: selection.rect.x + selection.rect.width / 2, y: selection.rect.y + selection.rect.height / 2 };
        setTimeout(() => {
          if (!selection) return;
          send('select.probe', { x: center.x, y: center.y }).then(descriptor => {
            if (!descriptor || !selection) return;
            selection = { ...selection, ...descriptor, locator: selection.locator, source_hint: descriptor.source_hint || selection.source_hint };
            renderOverlay();
            renderInspector();
          }).catch(() => {});
        }, 180);
      }
      if (autoSend) autoSendDraft();
    }).catch(error => {
      ghostRect = null;
      renderOverlay();
      showError(error.message || '应用修改失败');
    });
  }

  function commitMultiOp(kind, data) {
    const items = multiSelection.slice();
    if (!items.length) return;
    const sends = items.map(item => send('edit.commit', {
      op: {
        id: '', kind, target: item.locator, data,
        actor: 'human', status: 'draft', before: null, after: null,
        source_hint: item.source_hint || null,
      },
    }).catch(showError));
    Promise.all(sends).then(() => {
      multiSelection = [];
      applySelection(null);
    });
  }

  function pickAt(point, openText) {
    if (busy) return;
    send('select.pick', { x: point.x, y: point.y }).then(descriptor => {
      if (!descriptor) { applySelection(null); return; }
      applySelection(descriptor, descriptor.rect);
      if (openText) openTextEditor(descriptor);
    }).catch(showError);
  }

  function scheduleHover(point) {
    const seq = ++hoverSeq;
    clearTimeout(hoverTimer);
    hoverTimer = setTimeout(() => {
      if (seq !== hoverSeq || drag) return;
      send('select.probe', { x: point.x, y: point.y }).then(descriptor => {
        if (seq !== hoverSeq || drag) return;
        hover = descriptor && descriptor.rect ? descriptor : null;
        renderOverlay();
      }).catch(() => {});
    }, 50);
  }

  function modifiersOf(event) {
    return (event.altKey ? 1 : 0) | (event.ctrlKey ? 2 : 0) | (event.metaKey ? 4 : 0) | (event.shiftKey ? 8 : 0);
  }

  function onWheel(event) {
    if (mode !== 'browse' || busy) return;
    event.preventDefault();
    const point = clientToPage(event.clientX, event.clientY);
    const scale = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? 400 : 1;
    send('input.mouse', {
      kind: 'wheel', x: point.x, y: point.y, button: 'none', buttons: 0,
      delta_x: event.deltaX * scale, delta_y: event.deltaY * scale, modifiers: modifiersOf(event),
    }).catch(() => {});
  }

  function onKeyDown(event) {
    if (mode !== 'browse' || busy) return;
    if (composing || event.isComposing) return;
    const modifier = (event.altKey ? 1 : 0) | (event.ctrlKey ? 2 : 0) | (event.metaKey ? 4 : 0) | (event.shiftKey ? 8 : 0);
    const printable = event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey;
    if (printable) {
      event.preventDefault();
      send('input.key', { kind: 'keydown', key: event.key, code: event.code, text: event.key, modifiers: modifier }).catch(() => {});
      send('input.key', { kind: 'keyup', key: event.key, code: event.code, modifiers: modifier }).catch(() => {});
      return;
    }
    if (['Enter', 'Tab', 'Backspace', 'Delete', 'ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown', 'Escape'].includes(event.key) || event.ctrlKey || event.metaKey) {
      if (event.key === 'Tab' && !event.ctrlKey && !event.altKey) { /* let page handle tab */ }
      event.preventDefault();
      send('input.key', { kind: 'keydown', key: event.key, code: event.code, text: event.key === 'Enter' ? '\r' : undefined, modifiers: modifier }).catch(() => {});
      send('input.key', { kind: 'keyup', key: event.key, code: event.code, modifiers: modifier }).catch(() => {});
    }
  }

  function onKeyUp(event) {
    if (mode !== 'browse') return;
    // keyup is already paired with keydown for printable and control keys.
  }

  function openTextEditor(descriptor) {
    if (!descriptor?.rect) return;
    const box = pageToSurface(descriptor.rect);
    const computed = descriptor.computed || {};
    el.textEditor.hidden = false;
    el.textEditor.value = descriptor.text || '';
    el.textEditor.style.left = `${box.left}px`;
    el.textEditor.style.top = `${box.top}px`;
    el.textEditor.style.width = `${Math.max(80, box.width)}px`;
    el.textEditor.style.height = `${Math.max(28, box.height)}px`;
    const size = parseFloat(computed.fontSize) || 14;
    el.textEditor.style.fontSize = `${Math.max(11, size * fit)}px`;
    el.textEditor.style.fontWeight = computed.fontWeight || '400';
    el.textEditor.style.textAlign = computed.textAlign || 'left';
    el.textEditor.focus();
    el.textEditor.select();
  }

  function onTextEditorKey(event) {
    if (event.key === 'Escape') {
      event.preventDefault();
      el.textEditor.hidden = true;
      return;
    }
    if (event.key === 'Enter' && !event.shiftKey && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      const text = el.textEditor.value;
      el.textEditor.hidden = true;
      if (selection) selection.text = text;
      commitOp('text.set', { text });
    } else if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      const text = el.textEditor.value;
      el.textEditor.hidden = true;
      if (selection) selection.text = text;
      commitOp('text.set', { text });
    }
  }

  function onPanelKey(event) {
    if (!root?.contains(event.target) || !ctx) return;
    const target = event.target;
    const typing = target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable);
    if (typing) return;
    if (mode !== 'browse') {
      if (event.key === 'Escape') { event.preventDefault(); applySelection(null); return; }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'z') {
        event.preventDefault();
        if (event.shiftKey) redoLast(); else undoLast();
        return;
      }
      if (!event.ctrlKey && !event.metaKey && !event.altKey) {
        const key = event.key.toLowerCase();
        if (key === 'v') { event.preventDefault(); setMode('select'); return; }
        if (key === 't') { event.preventDefault(); setMode('text'); return; }
        if (key === 'h') { event.preventDefault(); setMode('browse'); return; }
      }
    }
  }

  function navigate(url) {
    setStatus('加载中…');
    send('navigate', { url, allow_private: true }).then(() => {
      applySelection(null);
      if (document.activeElement === el.emptyInput) el.emptyInput.value = '';
    }).catch(error => {
      showError(error.message || '无法打开页面');
    });
  }

  function command(name) {
    send(name).then(() => applySelection(null)).catch(showError);
  }

  function undoLast() {
    const target = [...ops].reverse().find(op => op.status !== 'reverted');
    if (!target) return;
    send('edit.undo', { op_id: target.id }).then(() => {
      redoStack.push(target.id);
      applySelection(null);
    }).catch(showError);
  }

  function redoLast() {
    const opId = redoStack.pop();
    if (!opId) return;
    send('edit.redo', { op_id: opId }).catch(showError);
  }

  function opSummary(op) {
    const target = op.target?.selectors?.[0] || op.target?.tag || '元素';
    const data = op.data || {};
    switch (op.kind) {
      case 'style.set': return `${target} ${data.property} → ${data.value}`;
      case 'style.remove': return `${target} 移除 ${data.property}`;
      case 'text.set': return `${target} 文本 → “${String(data.text || '').slice(0, 48)}”`;
      case 'element.move': return `${target} 移动 (${data.dx || 0}, ${data.dy || 0})`;
      case 'element.resize': return `${target} 尺寸 ${data.width || 0} × ${data.height || 0}`;
      case 'element.delete': return `${target} 删除`;
      case 'element.duplicate': return `${target} 复制`;
      case 'attr.set': return `${target} ${data.name} → ${String(data.value || '').slice(0, 40)}`;
      case 'html.set': return `${target} 替换 HTML`;
      default: return `${target} ${op.kind}`;
    }
  }

  function renderTabs() {
    if (!el.tabBar) return;
    const tabs = Array.isArray(state.tabs) ? state.tabs : [];
    el.tabBar.replaceChildren();
    el.tabBar.hidden = tabs.length <= 1 && !state.url;
    if (!tabs.length) return;
    for (const tab of tabs) {
      const item = h('div', `ba-br-tab${tab.active ? ' is-active' : ''}`);
      item.setAttribute('role', 'tab');
      item.setAttribute('aria-selected', String(!!tab.active));
      const label = button(tab.title || tab.url || '新标签页', tab.url || tab.title || '', () => switchTab(tab.tab_id), 'ba-br-tab-main');
      item.append(label);
      if (tabs.length > 1) {
        item.append(button('×', '关闭标签页', event => {
          event.stopPropagation();
          closeTab(tab.tab_id);
        }, 'ba-br-tab-close'));
      }
      el.tabBar.append(item);
    }
    el.tabBar.append(button('＋', '新建标签页', newTab, 'ba-br-tab-add'));
  }

  function newTab() {
    send('tab.new', {}).then(() => {
      applySelection(null);
      refreshDiagnostics();
    }).catch(showError);
  }

  function switchTab(tabId) {
    send('tab.switch', { tab_id: tabId }).then(() => {
      applySelection(null);
      refreshDiagnostics();
    }).catch(showError);
  }

  function closeTab(tabId) {
    send('tab.close', { tab_id: tabId }).then(() => {
      applySelection(null);
      refreshDiagnostics();
    }).catch(showError);
  }

  function scheduleDiagnosticsRefresh() {
    clearTimeout(diagnosticsTimer);
    diagnosticsTimer = setTimeout(() => {
      diagnosticsTimer = null;
      refreshDiagnostics();
    }, 250);
  }

  function refreshDiagnostics() {
    if (!ws || ws.readyState !== 1) return;
    send('diagnostics', { limit: 200 }).then(data => {
      if (!data || destroyed) return;
      const logs = Array.isArray(data.logs) ? data.logs : diagnostics.logs;
      diagnostics = {
        logs: mergeDiagnosticLogs(logs, diagnostics.logs),
        network: Array.isArray(data.network) ? data.network : diagnostics.network,
        failures: Array.isArray(data.failures) ? data.failures : diagnostics.failures,
        performance: data.performance || diagnostics.performance,
        epoch: data.epoch || diagnostics.epoch,
      };
      renderDock();
    }).catch(() => {});
  }

  function mergeDiagnosticLogs(primary, extra) {
    const seen = new Set();
    const result = [];
    for (const entry of [...primary, ...extra]) {
      const key = entry && entry.seq != null ? `s:${entry.seq}` : `t:${entry && entry.ts}:${entry && entry.text}`;
      if (seen.has(key)) continue;
      seen.add(key);
      result.push(entry);
    }
    result.sort((a, b) => (a.seq || 0) - (b.seq || 0));
    return result.slice(-300);
  }

  function handleDiagnostic(entry) {
    if (!entry || !entry.kind) return;
    if (entry.kind === 'reset') {
      diagnostics = { logs: [], network: [], failures: [], performance: diagnostics.performance, epoch: entry.epoch || diagnostics.epoch + 1 };
      if (dockTab === 'console') renderDock();
      else updateDockLabels();
      return;
    }
    if (entry.seq != null && diagnostics.logs.some(item => item.seq === entry.seq)) return;
    diagnostics.logs = mergeDiagnosticLogs(diagnostics.logs, [entry]);
    if (dockTab === 'console') renderDock();
    else updateDockLabels();
  }

  function updateDockLabels() {
    if (!el.dockButtons) return;
    const errors = diagnostics.logs.filter(item => item.level === 'error').length;
    el.dockButtons.changes.textContent = `修改 (${ops.filter(op => op.status === 'draft').length})`;
    el.dockButtons.trace.textContent = `操作记录 (${trace.length})`;
    if (el.dockButtons.console) el.dockButtons.console.textContent = `控制台${errors ? ` (${errors})` : ''}`;
  }

  function renderDock() {
    if (!el.dockBody) return;
    updateDockLabels();
    for (const [id, b] of Object.entries(el.dockButtons)) {
      b.setAttribute('aria-selected', String(dockTab === id));
      b.classList.toggle('is-active', dockTab === id);
    }
    el.dockCount.textContent = dockTab === 'console'
      ? `${diagnostics.logs.length} 条日志`
      : (ops.length ? `${ops.filter(op => op.status === 'draft').length} 待发送` : '');
    el.recordToggle.hidden = dockTab !== 'trace';
    el.clearTrace.hidden = dockTab !== 'trace';
    el.liveToggle.hidden = dockTab !== 'trace';
    el.refreshDiag.hidden = dockTab !== 'console';
    el.dockBody.replaceChildren();
    if (dockTab === 'console') { renderConsoleDock(); return; }
    if (dockTab === 'changes') {
      if (!ops.length) {
        el.dockBody.append(h('div', 'ba-br-muted ba-br-dock-empty', '还没有修改。切到“选择”模式点击元素，然后拖动或缩放。'));
        return;
      }
      for (const op of [...ops].reverse()) {
        const row = h('div', 'ba-br-op');
        row.dataset.status = op.status;
        const main = h('div', 'ba-br-op-main');
        const title = h('div', 'ba-br-op-title', opSummary(op));
        const meta = h('div', 'ba-br-op-meta');
        const chip = h('span', 'ba-br-chip', STATUS_LABEL[op.status] || op.status);
        chip.dataset.status = op.status;
        const actor = h('span', '', op.actor === 'agent' ? 'Agent' : '我');
        meta.append(chip, actor);
        if (op.note) meta.append(h('span', 'ba-br-muted', op.note));
        main.append(title, meta);
        const actions = h('div', 'ba-br-op-actions');
        if (op.status === 'draft' || op.status === 'stale') {
          actions.append(button('撤销', '撤销修改', () => undoLast()));
          actions.append(button('发送', '发送这一项', () => openSendSheet([op.id])));
        } else if (op.status === 'sent') {
          actions.append(button('撤回', '撤回修改', () => {
            send('edits.retract', { op_ids: [op.id] }).catch(showError);
          }));
        } else if (op.status === 'reverted') {
          actions.append(button('重做', '重做修改', () => {
            send('edit.redo', { op_id: op.id }).catch(showError);
          }));
        }
        actions.append(button('定位', '定位到元素', () => {
          if (op.target) {
            applySelection({ tag: op.target.tag || '元素', locator: op.target, rect: op.rect || { x: 0, y: 0, width: 0, height: 0 } });
          }
        }));
        row.append(main, actions);
        el.dockBody.append(row);
      }
      return;
    }
    if (!trace.length) {
      el.dockBody.append(h('div', 'ba-br-muted ba-br-dock-empty', '还没有操作记录。'));
      return;
    }
    for (const action of [...trace].reverse()) {
      const row = h('div', 'ba-br-trace-row');
      const who = h('span', 'ba-br-trace-who', action.actor === 'agent' ? 'Agent' : '我');
      who.dataset.actor = action.actor || 'human';
      const kind = h('span', 'ba-br-trace-kind', KIND_LABEL[action.kind] || action.kind);
      const summary = h('span', 'ba-br-trace-summary', action.summary || '');
      const time = h('span', 'ba-br-trace-time', formatTime(action.ts));
      row.append(who, kind, summary);
      if (action.redacted) row.append(h('span', 'ba-br-chip', '已脱敏'));
      row.append(time);
      el.dockBody.append(row);
    }
  }

  function renderConsoleDock() {
    const filterBar = h('div', 'ba-br-console-filter');
    for (const [id, label] of [['all', '全部'], ['error', '错误'], ['warn', '警告'], ['network', '网络'], ['subframe', '子目标']]) {
      const b = button(label, label, () => { consoleFilter = id; renderDock(); });
      b.classList.toggle('is-active', consoleFilter === id);
      b.setAttribute('aria-pressed', String(consoleFilter === id));
      filterBar.append(b);
    }
    filterBar.append(button('导出', '导出诊断 JSON', exportDiagnostics));
    const perf = diagnostics.performance;
    if (perf) {
      const summary = h('div', 'ba-br-perf');
      const nav = perf.timings && perf.timings.navigation;
      const memory = perf.timings && perf.timings.memory;
      const metrics = perf.metrics || {};
      const parts = [];
      if (nav) {
        if (nav.domContentLoaded != null) parts.push(`DOMContentLoaded ${Math.round(nav.domContentLoaded)}ms`);
        if (nav.loadEventEnd != null) parts.push(`load ${Math.round(nav.loadEventEnd)}ms`);
        if (nav.responseStart != null) parts.push(`TTFB ${Math.round(nav.responseStart)}ms`);
      }
      if (perf.timings && perf.timings.resourceCount != null) parts.push(`资源 ${perf.timings.resourceCount}`);
      if (memory && memory.usedJSHeapSize != null) parts.push(`JS 堆 ${(memory.usedJSHeapSize / 1048576).toFixed(1)}MB`);
      for (const [key, label] of [['ScriptDuration', '脚本'], ['LayoutDuration', '布局'], ['RecalcStyleDuration', '样式'], ['TaskDuration', '任务']]) {
        if (metrics[key] != null) parts.push(`${label} ${(metrics[key] * 1000).toFixed(1)}ms`);
      }
      if (metrics.Nodes != null) parts.push(`节点 ${metrics.Nodes}`);
      if (diagnostics.failures.length) parts.push(`失败请求 ${diagnostics.failures.length}`);
      const vitals = perf.vitals || {};
      if (vitals.lcp && vitals.lcp.value != null) parts.push(`LCP ${Math.round(vitals.lcp.value)}ms`);
      if (vitals.cls != null) parts.push(`CLS ${Number(vitals.cls).toFixed(3)}`);
      if (vitals.inp != null) parts.push(`INP ${Math.round(vitals.inp)}ms`);
      if (Array.isArray(vitals.longTasks) && vitals.longTasks.length) parts.push(`长任务 ${vitals.longTasks.length}`);
      summary.textContent = parts.length ? parts.join(' · ') : '暂无性能数据';
      filterBar.append(summary);
    }
    el.dockBody.append(filterBar);
    if (consoleFilter === 'network') {
      if (!diagnostics.network.length) {
        el.dockBody.append(h('div', 'ba-br-muted ba-br-dock-empty', '还没有网络请求。'));
        return;
      }
      for (const entry of [...diagnostics.network].reverse()) {
        const row = h('div', 'ba-br-console-row ba-br-network-row');
        row.dataset.level = entry.failed || (entry.status || 0) >= 400 ? 'error' : 'info';
        const status = h('span', 'ba-br-level', entry.failed ? 'FAIL' : String(entry.status || '…'));
        const method = h('span', 'ba-br-console-source', `${entry.method || 'GET'}${entry.type ? ` · ${entry.type}` : ''}`);
        const text = h('span', 'ba-br-console-text', entry.url || '');
        text.title = entry.url || '';
        const details = entry.failed
          ? (entry.error || 'request failed')
          : `${Math.round(entry.duration_ms || 0)}ms · ${entry.size || 0}B${entry.from_cache ? ' · cache' : ''}`;
        const where = h('span', 'ba-br-console-loc', details);
        where.title = details;
        row.append(status, method, text, where, h('span', 'ba-br-trace-time', formatTime(entry.ts)));
        el.dockBody.append(row);
      }
      return;
    }
    const visible = diagnostics.logs.filter(entry => {
      if (consoleFilter === 'all') return true;
      if (consoleFilter === 'error') return entry.level === 'error';
      if (consoleFilter === 'warn') return entry.level === 'warn';
      if (consoleFilter === 'subframe') return entry.target_type && entry.target_type !== 'page';
      return true;
    });
    if (!visible.length) {
      el.dockBody.append(h('div', 'ba-br-muted ba-br-dock-empty', '还没有控制台日志。页面输出、未捕获异常、网络错误和 CSP 日志会出现在这里。'));
      return;
    }
    for (const entry of [...visible].reverse()) {
      const row = h('div', 'ba-br-console-row');
      row.dataset.level = entry.level || 'info';
      const level = h('span', 'ba-br-level', String(entry.level || 'info').toUpperCase());
      const source = h('span', 'ba-br-console-source', entry.source || entry.kind || 'log');
      const text = h('span', 'ba-br-console-text', entry.text || '');
      text.title = entry.text || '';
      const location = entry.url
        ? `${entry.url}${entry.line ? `:${entry.line}` : ''}${entry.column ? `:${entry.column}` : ''}`
        : '';
      const where = h('span', 'ba-br-console-loc', location);
      where.title = location;
      row.append(level, source, text, where, h('span', 'ba-br-trace-time', formatTime(entry.ts)));
      if (entry.target_type && entry.target_type !== 'page') {
        row.append(h('span', 'ba-br-target', entry.target_type));
      }
      el.dockBody.append(row);
    }
  }

  function exportDiagnostics() {
    const payload = {
      exportedAt: new Date().toISOString(),
      state: { url: state.url, title: state.title, viewport: state.viewport, epoch: diagnostics.epoch },
      diagnostics,
    };
    const blob = new Blob([JSON.stringify(payload, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = 'blora-browser-diagnostics.json';
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function formatTime(ts) {
    if (!ts) return '';
    try { return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' }); }
    catch (_) { return ''; }
  }

  function renderInspector() {
    if (!el.inspectorBody) return;
    for (const [id, b] of Object.entries(el.inspectorTabs)) {
      b.setAttribute('aria-selected', String(inspectorTab === id));
      b.classList.toggle('is-active', inspectorTab === id);
    }
    el.inspectorEmpty.hidden = !!selection;
    el.inspectorBody.hidden = !selection;
    el.inspectorBody.replaceChildren();
    if (!selection) { el.breadcrumb.textContent = ''; return; }
    if (multiSelection.length > 1) {
      const multi = h('section', 'ba-br-style-group');
      multi.append(h('h4', '', `已选 ${multiSelection.length} 个元素`));
      const row = h('div', 'ba-br-op-actions');
      row.append(
        button('批量隐藏', '隐藏所有选中元素', () => commitMultiOp('style.set', { property: 'display', value: 'none' })),
        button('批量删除', '删除所有选中元素', () => {
          if (!confirm(tr(`删除选中的 ${multiSelection.length} 个元素？`))) return;
          commitMultiOp('element.delete', {});
        }),
        button('清空选择', '清空多选', () => { multiSelection = []; renderOverlay(); renderInspector(); }),
      );
      multi.append(row);
      el.inspectorBody.append(multi);
    }
    const path = selection.locator?.path || selection.tag || '';
    el.breadcrumb.textContent = path.split(' > ').slice(-3).join(' > ');
    if (inspectorTab === 'element') {
      renderElementTab();
      return;
    }
    const scopeRow = h('label', 'ba-br-field ba-br-scope');
    scopeRow.append(h('span', '', '作用域'));
    const scopeSelect = h('select', 'ba-br-value');
    for (const [id, label] of [['all', '所有尺寸'], ['current', '当前视口'], ['mobile', '手机 (<768)'], ['tablet', '平板 (768–1024)'], ['desktop', '桌面 (>1024)']]) {
      const option = h('option', '', label);
      option.value = id;
      option.selected = editScope === id;
      scopeSelect.append(option);
    }
    scopeSelect.onchange = () => { editScope = scopeSelect.value; };
    scopeRow.append(scopeSelect);
    el.inspectorBody.append(scopeRow);
    const computed = selection.computed || {};
    const groups = [
      ['布局', [['display', computed.display], ['width', computed.width], ['height', computed.height], ['position', computed.position]]],
      ['间距', [['padding', computed.paddingTop], ['margin', computed.marginTop], ['gap', computed.gap]]],
      ['排版', [['font-size', computed.fontSize], ['font-weight', computed.fontWeight], ['line-height', computed.lineHeight], ['text-align', computed.textAlign], ['color', computed.color]]],
      ['填充', [['background-color', computed.backgroundColor]]],
      ['描边', [['border', computed.border], ['border-radius', computed.borderRadius]]],
      ['效果', [['opacity', computed.opacity], ['box-shadow', computed.boxShadow]]],
    ];
    for (const [title, fields] of groups) {
      const group = h('section', 'ba-br-style-group');
      group.append(h('h4', '', title));
      for (const [prop, value] of fields) {
        if (value == null || value === '') continue;
        const row = h('label', 'ba-br-field');
        row.append(h('span', '', prop));
        const input = h('input', 'ba-br-value');
        input.value = value;
        input.title = value;
        input.onchange = () => {
          if (input.value.trim() === String(value).trim()) return;
          commitOp('style.set', { property: prop, value: input.value.trim() });
          if (selection) selection.computed = { ...selection.computed, [camel(prop)]: input.value.trim() };
        };
        row.append(input);
        group.append(row);
      }
      el.inspectorBody.append(group);
    }
  }

  function renderElementTab() {
    const info = h('section', 'ba-br-style-group');
    info.append(h('h4', '', '元素'));
    const rows = [
      ['标签', selection.tag],
      ['id', selection.id || '—'],
      ['class', (selection.classes || []).join(' ') || '—'],
      ['可编辑', selection.editable ? '是' : '否'],
      ['源码提示', selection.source_hint ? `${selection.source_hint.framework || ''} ${selection.source_hint.file || ''}${selection.source_hint.line ? ':' + selection.source_hint.line : ''}`.trim() : '—'],
    ];
    if (selection.pseudo?.before) rows.push(['::before', `${selection.pseudo.before}（需源码编辑）`]);
    if (selection.pseudo?.after) rows.push(['::after', `${selection.pseudo.after}（需源码编辑）`]);
    for (const [label, value] of rows) {
      const row = h('div', 'ba-br-info-row');
      row.append(h('span', '', label), h('code', '', String(value)));
      info.append(row);
    }
    el.inspectorBody.append(info);
    const textGroup = h('section', 'ba-br-style-group');
    textGroup.append(h('h4', '', '文本'));
    const textInput = h('textarea', 'ba-br-text-input');
    textInput.value = selection.text || '';
    textInput.rows = 3;
    const apply = button('应用文本', '应用文本', () => {
      commitOp('text.set', { text: textInput.value });
      if (selection) selection.text = textInput.value;
    });
    textGroup.append(textInput, apply);
    el.inspectorBody.append(textGroup);

    const classGroup = h('section', 'ba-br-style-group');
    classGroup.append(h('h4', '', 'Class'));
    const chips = h('div', 'ba-br-chips');
    for (const name of selection.classes || []) {
      const chip = button(name, `移除 class ${name}`, () => commitOp('class.toggle', { name, on: false }), 'ba-br-chip-btn');
      chips.append(chip);
    }
    const classRow = h('div', 'ba-br-add-row');
    const classInput = h('input', 'ba-br-value');
    classInput.placeholder = '添加 class';
    classRow.append(classInput, button('添加', '添加 class', () => {
      const name = classInput.value.trim();
      if (!name) return;
      commitOp('class.toggle', { name, on: true });
    }));
    classGroup.append(chips, classRow);
    el.inspectorBody.append(classGroup);

    const attrGroup = h('section', 'ba-br-style-group');
    attrGroup.append(h('h4', '', '属性'));
    for (const [name, value] of Object.entries(selection.attributes || {})) {
      const row = h('div', 'ba-br-attr-row');
      row.append(h('span', 'ba-br-attr-name', name));
      const input = h('input', 'ba-br-value');
      input.value = value == null ? '' : String(value);
      input.title = `${name}=${value}`;
      input.onchange = () => {
        if (input.value === String(value ?? '')) return;
        commitOp('attr.set', { name, value: input.value });
      };
      row.append(input, button('×', `移除属性 ${name}`, () => commitOp('attr.remove', { name })));
      attrGroup.append(row);
    }
    const attrRow = h('div', 'ba-br-add-row');
    const attrName = h('input', 'ba-br-value');
    attrName.placeholder = '属性名';
    const attrValue = h('input', 'ba-br-value');
    attrValue.placeholder = '值';
    attrRow.append(attrName, attrValue, button('添加', '添加属性', () => {
      const name = attrName.value.trim();
      if (!name || !/^[a-zA-Z_:][a-zA-Z0-9_.:-]*$/.test(name)) return;
      commitOp('attr.set', { name, value: attrValue.value });
    }));
    attrGroup.append(attrRow);
    el.inspectorBody.append(attrGroup);

    const structure = h('section', 'ba-br-style-group');
    structure.append(h('h4', '', '结构'));
    const actions = h('div', 'ba-br-op-actions');
    actions.append(
      button('上移', '上移元素', () => commitOp('element.reorder', { direction: 'up' })),
      button('下移', '下移元素', () => commitOp('element.reorder', { direction: 'down' })),
      button('复制', '复制元素', () => commitOp('element.duplicate', {})),
      button('隐藏', '隐藏元素', () => commitOp('style.set', { property: 'display', value: 'none' })),
      button('删除', '删除元素', () => {
        if (!confirm(tr('删除选中的元素？'))) return;
        send('edit.commit', { op: {
          id: '', kind: 'element.delete', target: selection.locator, data: {},
          actor: 'human', status: 'draft', before: null, after: null,
          source_hint: selection.source_hint || null,
        } }).then(() => applySelection(null)).catch(showError);
      }),
    );
    structure.append(actions);
    const htmlInput = h('textarea', 'ba-br-text-input');
    htmlInput.rows = 3;
    htmlInput.placeholder = '高级：替换选中元素的 outerHTML';
    const htmlApply = button('替换 HTML', '替换 outerHTML', () => {
      if (!htmlInput.value.trim()) return;
      if (!confirm(tr('替换元素 HTML 会丢失该元素上的事件监听，继续？'))) return;
      commitOp('html.set', { html: htmlInput.value });
    });
    structure.append(htmlInput, htmlApply);
    el.inspectorBody.append(structure);
  }

  function camel(prop) {
    return prop.replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
  }

  function openSendSheet(onlyIds) {
    const drafts = ops.filter(op => op.status === 'draft');
    const chosen = Array.isArray(onlyIds) ? drafts.filter(op => onlyIds.includes(op.id)) : drafts;
    if (!chosen.length) {
      showError('没有可发送的修改');
      return;
    }
    el.sheet.hidden = false;
    el.sheet.replaceChildren();
    const head = h('div', 'ba-br-sheet-head');
    head.append(h('strong', '', '发送给 Agent'));
    head.append(button('取消', '关闭', () => { el.sheet.hidden = true; }));
    const pageInfo = h('div', 'ba-br-muted', `${state.title || '当前页面'} · ${state.viewport?.width || 0} × ${state.viewport?.height || 0}`);
    const list = h('div', 'ba-br-sheet-list');
    const selected = new Set(chosen.map(op => op.id));
    for (const op of chosen) {
      const label = h('label', 'ba-br-sheet-item');
      const box = h('input');
      box.type = 'checkbox';
      box.checked = true;
      box.onchange = () => { if (box.checked) selected.add(op.id); else selected.delete(op.id); };
      label.append(box, h('span', '', opSummary(op)));
      list.append(label);
    }
    const instruction = h('textarea', 'ba-br-instruction');
    instruction.rows = 2;
    instruction.placeholder = '补充说明（可选），例如：保持现有间距体系，优先改组件样式变量';
    const traceLabel = h('label', 'ba-br-sheet-item');
    const traceBox = h('input');
    traceBox.type = 'checkbox';
    traceBox.checked = true;
    traceLabel.append(traceBox, h('span', '', `同时发送最近操作记录（${Math.min(trace.length, 30)} 条）`));
    const autoLabel = h('label', 'ba-br-sheet-item');
    const autoBox = h('input');
    autoBox.type = 'checkbox';
    autoBox.checked = autoSend;
    autoBox.onchange = () => {
      autoSend = autoBox.checked;
      try { localStorage.setItem('blora-br-auto-send', autoSend ? '1' : '0'); } catch (_) {}
    };
    autoLabel.append(autoBox, h('span', '', '以后自动发送每次修改'));
    const actions = h('div', 'ba-br-sheet-actions');
    const confirm = button('发送给 Agent', '发送', async () => {
      confirm.disabled = true;
      try {
        const ids = [...selected];
        if (!ids.length) throw new Error('至少选择一项修改');
        const result = await send('edits.send', { op_ids: ids, instruction: instruction.value.trim() });
        el.sheet.hidden = true;
        await deliverToAgent(result.text || '');
        showToast('已发送给 Agent');
      } catch (error) {
        confirm.disabled = false;
        showError(error.message || '发送失败');
      }
    }, 'ba-br-send');
    actions.append(button('取消', '取消', () => { el.sheet.hidden = true; }), confirm);
    el.sheet.append(head, pageInfo, list, instruction, traceLabel, autoLabel, actions);
  }

  async function deliverToAgent(text) {
    const page = ctx?.page;
    const attachment = lastFrame && el.canvas.width
      ? { kind: 'image', mime: 'image/png', filename: 'browser-after.png', dataUrl: el.canvas.toDataURL('image/png') }
      : null;
    if (page?.streaming) {
      if (typeof page.queueLocalInput === 'function') {
        await page.queueLocalInput(text, null);
        return;
      }
    }
    if (page && typeof page.sendLocal === 'function') {
      await page.sendLocal(text, attachment ? [attachment] : []);
      return;
    }
    throw new Error('当前页面无法发送消息');
  }

  function autoSendDraft() {
    const drafts = ops.filter(op => op.status === 'draft');
    if (!drafts.length) return;
    const ids = drafts.map(op => op.id);
    send('edits.send', { op_ids: ids, instruction: '' }).then(result => {
      el.sheet.hidden = true;
      return deliverToAgent(result.text || '');
    }).catch(showError);
  }

  function showToast(text) {
    if (!el.toast) return;
    el.toast.textContent = text;
    el.toast.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.toast.hidden = true; }, 2400);
  }

  function handleActivity(message) {
    if (!el.agentPointer) return;
    if (message.phase === 'start') {
      clearTimeout(pointerHideTimer);
      clearTimeout(bannerHideTimer);
      el.banner.hidden = false;
      el.bannerText.textContent = message.summary || `Agent 正在${KIND_LABEL[message.action] || message.action}…`;
      el.takeover.hidden = false;
      if (!showAgentPointer) return;
      let x = null;
      let y = null;
      if (message.target_rect) {
        const r = message.target_rect;
        x = r.x + r.width / 2;
        y = r.y + r.height / 2;
      } else if (message.coords) {
        x = message.coords.x;
        y = message.coords.y;
      }
      if (x == null || y == null) return;
      el.agentPointer.hidden = false;
      el.agentPointer.style.left = `${x * fit}px`;
      el.agentPointer.style.top = `${y * fit}px`;
      el.agentPointerLabel.textContent = `Agent · ${message.label || KIND_LABEL[message.action] || message.action}`;
      el.agentPointer.classList.toggle('is-click', ['click', 'dblclick'].includes(message.action));
      if (['click', 'dblclick'].includes(message.action)) {
        el.agentPointer.classList.remove('is-ripple');
        void el.agentPointer.offsetWidth;
        el.agentPointer.classList.add('is-ripple');
      }
      return;
    }
    if (message.phase === 'end') {
      el.agentPointer.classList.remove('is-click', 'is-ripple');
      pointerHideTimer = setTimeout(() => { el.agentPointer.hidden = true; }, 1200);
      bannerHideTimer = setTimeout(() => {
        if (!busy) el.banner.hidden = true;
      }, 900);
    }
  }

  function takeover() {
    send('control.takeover').then(() => {
      el.agentPointer.hidden = true;
      el.agentPointer.classList.remove('is-click', 'is-ripple');
      el.bannerText.textContent = '你已接管浏览器';
      el.takeover.hidden = true;
      clearTimeout(bannerHideTimer);
      bannerHideTimer = setTimeout(() => { el.banner.hidden = true; }, 2000);
    }).catch(showError);
  }

  function handleDialog(message) {
    el.banner.hidden = false;
    el.bannerText.textContent = `页面对话框：${message.message || message.dialog_type}`;
    el.takeover.hidden = true;
    el.banner.querySelectorAll('.ba-br-dialog-action').forEach(node => node.remove());
    const accept = button('确定', '接受对话框', () => send('dialog', { accept: true }).then(() => { el.banner.hidden = true; }).catch(showError), 'ba-br-dialog-action');
    const cancel = button('取消', '拒绝对话框', () => send('dialog', { accept: false }).then(() => { el.banner.hidden = true; }).catch(showError), 'ba-br-dialog-action');
    el.banner.append(accept, cancel);
  }

  function mount(nextCtx) {
    const nextSession = nextCtx?.session?.daemonSessionId || nextCtx?.session?.threadId || '';
    if (ctx && sid() === nextSession && root && nextCtx.panel.contains(root)) {
      return;
    }
    unmount();
    ctx = nextCtx;
    root = ctx.panel;
    destroyed = false;
    try {
      showAgentPointer = localStorage.getItem('blora-br-pointer') !== '0';
      autoSend = localStorage.getItem('blora-br-auto-send') === '1';
    } catch (_) {}
    build();
    resizeObserver = new ResizeObserver(() => { layout(); });
    resizeObserver.observe(el.stage);
    layout();
    connect();
    root.addEventListener('keydown', onPanelKey);
  }

  function unmount() {
    destroyed = true;
    clearTimeout(reconnectTimer);
    clearTimeout(hoverTimer);
    clearTimeout(pointerHideTimer);
    clearTimeout(bannerHideTimer);
    clearTimeout(toastTimer);
    reconnectTimer = null;
    if (resizeObserver) { resizeObserver.disconnect(); resizeObserver = null; }
    if (ws) { try { ws.close(); } catch (_) {} ws = null; }
    for (const entry of pending.values()) entry.reject(new Error('浏览器面板已关闭'));
    pending.clear();
    document.body.classList.remove('ba-br-focus');
    frameBitmap?.close?.();
    frameBitmap = null;
    lastFrame = null;
    selection = null;
    multiSelection = [];
    hover = null;
    drag = null;
    ghostRect = null;
    ops = [];
    trace = [];
    diagnostics = { logs: [], network: [], failures: [], performance: null, epoch: 0 };
    liveTrace = false;
    consoleFilter = 'all';
    editScope = 'all';
    lastDiagUrl = '';
    clearTimeout(diagnosticsTimer);
    diagnosticsTimer = null;
    ctx = null;
    root = null;
    el = {};
  }

  window.BaBrowser = { mount, unmount, detach: unmount };
})();
