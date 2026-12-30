'use strict';

// Regression checks for desktop and web UI performance work:
// - desktop transcripts use the bounded row/node window
// - local transcript polling backs off while SSE is fresh
// - right panel layout/sync is frame-throttled and side chat streams as plain text
// - local adapter requests canonical events and coalesces run-state persistence
// - terminal output is batched per frame and resizing is frame-throttled
// - connector event subscriptions poll incrementally with a cached projection
// - desktop background watcher backs off while idle or offline
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

async function testAdapterCanonicalStreamAndCoalescedPersistence() {
  const storage = new Map();
  const writes = [];
  const requests = [];
  const nativeFetch = async (url) => {
    requests.push(String(url));
    return Response.json({});
  };
  const window = {
    location: { origin: 'http://127.0.0.1:18571' },
    fetch: nativeFetch,
    addEventListener() {},
  };
  const context = vm.createContext({
    window,
    document: { getElementById() { return null; }, addEventListener() {} },
    localStorage: {
      getItem: key => storage.get(key) ?? null,
      setItem: (key, value) => {
        writes.push(key);
        storage.set(key, String(value));
      },
    },
    Response,
    URL,
    TextEncoder,
    TextDecoder,
    crypto: require('node:crypto'),
    setTimeout,
    clearTimeout,
    console,
  });
  storage.set('blora-local-runs', JSON.stringify({
    sessions: {
      ses_perf: { request_id: 'req_perf', run_id: 'run_perf', status: 'running' },
    },
    recoveries: {},
  }));
  vm.runInContext(read('web/blora-local-adapter.js'), context, { filename: 'blora-local-adapter.js' });
  assert.match(read('web/blora-local-adapter.js'), /events\?after=\$\{encodeURIComponent\(after\)\}&canonical=true/);
  writes.length = 0;
  requests.length = 0;

  const api = window.__bloraLocalAdapter;
  assert.ok(api && typeof api.normalizeServerEvent === 'function');

  for (let index = 1; index <= 20; index += 1) {
    const frame = await api.normalizeServerEvent('ses_perf', {
      sequence: index,
      type: 'assistant.delta',
      canonical: {
        sequence: index,
        run_id: 'run_perf',
        type: 'assistant.delta',
        payload: { text: `chunk-${index}` },
      },
    });
    assert.equal(frame.kind, 'run.event');
    assert.equal(frame.event.payload.text, `chunk-${index}`);
    assert.equal(frame.requestId, 'req_perf');
  }
  assert.equal(requests.length, 0, 'canonical frames must not fetch event history');
  await new Promise(resolve => setTimeout(resolve, 260));
  assert.equal(writes.length, 0, 'repeated running deltas must not rewrite localStorage');
  const done = await api.normalizeServerEvent('ses_perf', {
    sequence: 21,
    type: 'run.completed',
    canonical: { sequence: 21, run_id: 'run_perf', type: 'run.completed', payload: {} },
  });
  assert.equal(done.kind, 'run.status');
  assert.equal(done.status, 'succeeded');
  assert.equal(writes.filter(key => key === 'blora-local-runs').length, 1, 'terminal state persists immediately');
  const stored = JSON.parse(storage.get('blora-local-runs'));
  assert.equal(stored.sessions.ses_perf.status, 'succeeded');
}

function testStageFourStatic() {
  const agent = read('web/blora-agent.js');
  assert.match(agent, /this\._rowsForThreadWindow\(thread, blocks\) \|\| this\._threadWindow\(thread, blocks\)/);
  assert.doesNotMatch(agent, /watchLayout\s*\?\s*\(this\._rowsForThreadWindow/);
  assert.match(agent, /if \(this\.localSawSse && Date\.now\(\) - \(this\.localLastSseAt \|\| 0\) < 4000\) return;/);
  const css = read('web/blora-agent.css');
  assert.match(css, /#bloraAgentPage #baThread > \.ba-thread-history/);

  const panel = read('web/ba-right-panel.js');
  assert.match(panel, /ResizeObserver\(scheduleLayout\)/);
  assert.match(panel, /if \(syncFrame !== null\) return;/);
  assert.match(panel, /function scrollSideEnd/);
  assert.match(panel, /ba-markdown--streaming/);
  assert.match(panel, /md\.textContent = text \|\| ''/);
  assert.match(panel, /_baPendingSignature/);

  const adapter = read('web/blora-local-adapter.js');
  assert.match(adapter, /function persistRuns\(immediate = false\)/);
  assert.match(adapter, /runsPersistTimer = setTimeout/);
  assert.match(adapter, /persistRuns\(true\)/);
  assert.match(adapter, /const canonical = envelope\.canonical/);

  const pty = read('web/ba-pty.js');
  assert.match(pty, /let pendingOutput = \[\]/);
  assert.match(pty, /const queueOutput = data =>/);
  assert.match(pty, /requestAnimationFrame\(flushOutput\)/);
  assert.match(pty, /requestAnimationFrame\(applyResize\)/);

  const rpc = read('crates/blora-server/src/connector/rpc.rs');
  assert.match(rpc, /events_after_limit\(&session_id, after, MAX_EVENT_BATCH\)/);
  assert.match(rpc, /refresh_projection\(&session_id, &mut sub\.projection\)/);
  assert.match(rpc, /let last_sequence = row\.last_sequence;/);
  assert.doesNotMatch(rpc, /runtime\.events\(&/);

  const host = read('crates/blora-desktop/src/host.rs');
  assert.match(host, /fn watcher_interval\(has_daemon: bool, has_active_work: bool\)/);
  assert.match(host, /const WATCHER_IDLE_INTERVAL: Duration = Duration::from_secs\(12\)/);
  assert.match(host, /const WATCHER_OFFLINE_INTERVAL: Duration = Duration::from_secs\(20\)/);
  assert.match(host, /watcher_backs_off_when_idle_or_offline/);

  // Static delivery: one bundled design stylesheet, deferred scripts, gzip.
  const html = read('web/index.html');
  assert.match(html, /href="\/vendor\/blora\.bundle\.css"/);
  assert.doesNotMatch(html, /href="\/vendor\/blora\.css"/);
  const scriptTags = html.match(/<script src="[^"]+"[^>]*><\/script>/g) || [];
  assert.ok(scriptTags.length >= 20, 'expected the web runtime scripts');
  assert.equal(scriptTags.filter(tag => !/ defer[ >]/.test(tag)).length, 0, 'external scripts must be deferred for parallel loading');
  assert.match(read('crates/blora-server/build.rs'), /fn bundle_entry_css/);
  assert.match(read('crates/blora-server/src/assets.rs'), /fn accepts_gzip/);
  assert.match(read('crates/blora-server/src/assets.rs'), /fn cached_gzip/);

  // Transcript rendering caches per-unit output and counts live graphemes incrementally.
  const transcript = read('crates/blora-tui/src/view/transcript.rs');
  assert.match(transcript, /struct UnitRenderCache/);
  assert.match(transcript, /fn unit_for/);
  assert.match(transcript, /fingerprints: &\[u64\]/);
  assert.match(transcript, /live_grapheme_count/);
}

(async () => {
  await testAdapterCanonicalStreamAndCoalescedPersistence();
  testStageFourStatic();
  console.log('PASS: stage-four desktop/web performance checks');
})().catch(error => { console.error(error); process.exitCode = 1; });
