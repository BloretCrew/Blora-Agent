(function () {
  'use strict';
  let loading;
  function load(name) {
    return new Promise((resolve, reject) => {
      const script = document.createElement('script');
      script.src = `/vendor/xterm/${name}.js`;
      script.onload = resolve;
      script.onerror = () => reject(new Error(t('终端组件加载失败')));
      document.head.append(script);
    });
  }
  async function jsonRequest(url, options, body) {
    const response = await fetch(url, { ...options, method: 'POST', body: JSON.stringify(body) });
    const data = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(data.error || t('终端请求失败'));
    return data;
  }
  function mount({ page, connector, base, signal }) {
    const get = suffix => document.getElementById(`baRp${suffix}`);
    const host = get('Shell'), start = get('StartShell'), end = get('EndShell');
    const status = get('ShellStatus');
    let current;
    function controls(running, text) {
      start.disabled = start.hidden = running;
      end.hidden = host.hidden = !running;
      get('Refresh').disabled = running;
      status.textContent = text;
    }
    function finish(job, text) {
      if (current !== job) return;
      current = null;
      job.abort.abort();
      job.observer?.disconnect();
      job.term?.dispose();
      host.replaceChildren();
      controls(false, text);
      if (job.url) fetch(`${job.url}/close`, { method: 'POST', headers: job.headers, body: '{}', keepalive: true }).catch(() => {});
    }
    controls(false, '');
    const close = () => { if (current) finish(current, t('终端已关闭')); };
    end.onclick = close;
    signal.addEventListener('abort', close, { once: true });
    window.addEventListener('pagehide', close, { signal });
    start.onclick = async () => {
      if (current || signal.aborted) return;
      const job = current = { abort: new AbortController() };
      const options = { signal: job.abort.signal, credentials: 'same-origin' };
      start.disabled = true;
      try {
        loading ||= load('xterm').then(() => load('addon-fit')).catch(error => { loading = null; throw error; });
        await loading;
        job.headers = await page.csrfHeaders({ 'Content-Type': 'application/json' });
        if (current !== job) return;
        const post = (url, body) => jsonRequest(url, { ...options, headers: job.headers }, body);
        controls(true, connector.name || connector.id);
        const term = job.term = new window.Terminal({ fontSize: 13, scrollback: 2000, disableStdin: true,
          theme: { background: '#111720' } });
        const fit = new window.FitAddon.FitAddon();
        term.loadAddon(fit);
        term.open(host);
        let resizeFrame = null;
        const applyResize = () => {
          resizeFrame = null;
          if (current !== job) return;
          const dimensions = fit.proposeDimensions();
          if (dimensions) term.resize(Math.max(20, Math.min(240, dimensions.cols)), Math.max(5, Math.min(100, dimensions.rows)));
        };
        const resize = () => {
          if (resizeFrame !== null) return;
          resizeFrame = typeof requestAnimationFrame === 'function'
            ? requestAnimationFrame(applyResize)
            : setTimeout(applyResize, 16);
        };
        applyResize();
        const { terminalId } = await post(`${base}/open`, { cols: term.cols, rows: term.rows });
        if (current !== job) return;
        if (!terminalId || !/^[a-zA-Z0-9_-]+$/.test(terminalId)) throw new Error(t('终端标识无效'));
        job.url = `${base}/${terminalId}`;
        const response = await fetch(`${job.url}/events`, { ...options, headers: { Accept: 'text/event-stream' } });
        if (!response.ok) {
          const data = await response.json().catch(() => ({}));
          throw new Error(data.error || t('终端连接失败'));
        }
        if (current !== job) return;
        // One ordered writer; never replay keystrokes after an ambiguous network failure.
        let pending = '', size, writing = false;
        async function flush() {
          if (writing) return;
          writing = true;
          try {
            while (current === job && (size || pending)) {
              if (size) {
                const next = size;
                size = null;
                await post(`${job.url}/resize`, next);
              } else {
                const data = Array.from(pending).slice(0, 1000).join('');
                pending = pending.slice(data.length);
                await post(`${job.url}/input`, { data });
              }
            }
          } catch (error) { finish(job, error.message); }
          finally { writing = false; }
        }
        term.onData(data => {
          pending += data;
          if (pending.length > 65536) return finish(job, t('输入过长，终端已关闭'));
          flush();
        });
        term.onResize(({ cols, rows }) => { size = { cols, rows }; flush(); });
        job.observer = new ResizeObserver(resize);
        job.observer.observe(host);
        term.options.disableStdin = false;
        term.focus();
        // Batch terminal output frames into one write per animation frame so a
        // busy command does not trigger a full xterm repaint for every SSE frame.
        let pendingOutput = [];
        let outputFrame = null;
        const flushOutput = () => {
          outputFrame = null;
          if (current !== job || !pendingOutput.length) { pendingOutput = []; return; }
          const chunks = pendingOutput;
          pendingOutput = [];
          let total = 0;
          for (const raw of chunks) {
            try { total += atob(raw).length; } catch (_) {}
          }
          const merged = new Uint8Array(total);
          let offset = 0;
          for (const raw of chunks) {
            try {
              const binary = atob(raw);
              for (let i = 0; i < binary.length; i += 1) merged[offset++] = binary.charCodeAt(i);
            } catch (_) {}
          }
          if (offset) term.write(offset === merged.length ? merged : merged.subarray(0, offset));
        };
        const queueOutput = data => {
          pendingOutput.push(data);
          if (outputFrame !== null) return;
          outputFrame = typeof requestAnimationFrame === 'function'
            ? requestAnimationFrame(flushOutput)
            : setTimeout(flushOutput, 16);
        };
        await page.readLocalEvents(response, options.signal, frame => {
          if (current !== job) return;
          if (frame.kind === 'terminal.output') queueOutput(frame.data);
          if (frame.kind === 'terminal.exit') {
            flushOutput();
            finish(job, `${t('终端已退出')} ${frame.exitCode ?? ''}`);
          }
        });
        flushOutput();
        finish(job, t('终端连接已断开'));
      } catch (error) { finish(job, error.message); }
    };
  }
  window.BaPty = { mount };
})();
