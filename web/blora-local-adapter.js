(function () {
  'use strict';

  const nativeFetch = window.fetch.bind(window);
  const LOCAL_ID = 'local';
  const WORKSPACE_KEY = 'blora-local-workspaces';
  const RUNS_KEY = 'blora-local-runs';
  const SIDE_SESSIONS_KEY = 'blora-local-side-sessions';
  const encoder = new TextEncoder();

  const state = {
    workspacePaths: new Map(),
    workspaces: [],
    runRequestByRun: new Map(),
    runIdByRequest: new Map(),
    latestRunBySession: new Map(),
    recoveryBySession: new Map(),
  };

  function readJson(key, fallback) {
    try {
      const raw = localStorage.getItem(key);
      if (!raw) return fallback;
      const parsed = JSON.parse(raw);
      return parsed ?? fallback;
    } catch (_) {
      return fallback;
    }
  }

  function writeJson(key, value) {
    try { localStorage.setItem(key, JSON.stringify(value)); } catch (_) {}
  }

  let runsPersistTimer = null;
  function flushRuns() {
    if (runsPersistTimer !== null) {
      clearTimeout(runsPersistTimer);
      runsPersistTimer = null;
    }
    const sessions = {};
    for (const [sessionId, record] of state.latestRunBySession) sessions[sessionId] = record;
    const recoveries = {};
    for (const [sessionId, record] of state.recoveryBySession) recoveries[sessionId] = record;
    writeJson(RUNS_KEY, { sessions, recoveries });
  }
  // High-frequency stream events update the same in-memory run mapping dozens
  // of times per second. Keep terminal/recovery writes durable immediately and
  // coalesce intermediate running updates into a short trailing write.
  function persistRuns(immediate = false) {
    if (immediate) {
      flushRuns();
      return;
    }
    if (runsPersistTimer !== null) return;
    runsPersistTimer = setTimeout(() => {
      runsPersistTimer = null;
      flushRuns();
    }, 200);
  }
  try {
    window.addEventListener?.('pagehide', () => {
      if (runsPersistTimer !== null) flushRuns();
    }, { once: true });
  } catch (_) {}

  function loadRuns() {
    const stored = readJson(RUNS_KEY, { sessions: {} });
    const sessions = stored && typeof stored.sessions === 'object' ? stored.sessions : {};
    const recoveries = stored && typeof stored.recoveries === 'object' ? stored.recoveries : {};
    for (const [sessionId, record] of Object.entries(sessions)) {
      if (!record || typeof record !== 'object') continue;
      const normalized = {
        requestId: record.request_id || record.requestId || null,
        runId: record.run_id || record.runId || null,
        status: record.status || null,
        reviewedAt: record.reviewed_at || record.reviewedAt || null,
        replacementRequestId: record.recovery_replacement_request_id || record.replacementRequestId || null,
      };
      if (!normalized.requestId && !normalized.runId) continue;
      state.latestRunBySession.set(sessionId, normalized);
      if (normalized.runId && normalized.requestId) state.runRequestByRun.set(normalized.runId, normalized.requestId);
      if (normalized.requestId && normalized.runId) state.runIdByRequest.set(normalized.requestId, normalized.runId);
    }
    for (const [sessionId, record] of Object.entries(recoveries)) {
      if (!record || typeof record !== 'object') continue;
      const requestId = record.requestId || record.request_id || null;
      const pendingReplacementId = record.pendingReplacementId || record.pending_replacement_id || null;
      const confirmedReplacementId = record.confirmedReplacementId || record.confirmed_replacement_id || null;
      if (!requestId) continue;
      state.recoveryBySession.set(sessionId, {
        requestId,
        pendingReplacementId,
        confirmedReplacementId,
        reviewedAt: confirmedReplacementId ? (record.reviewedAt || record.reviewed_at || null) : null,
      });
    }
  }

  function rememberRecovery(sessionId, record) {
    if (!record?.requestId) return;
    const previous = state.recoveryBySession.get(sessionId);
    const existing = previous?.requestId === record.requestId ? previous : null;
    const next = {
      requestId: record.requestId,
      pendingReplacementId: record.pendingReplacementId !== undefined
        ? record.pendingReplacementId
        : existing?.pendingReplacementId || null,
      confirmedReplacementId: record.confirmedReplacementId !== undefined
        ? record.confirmedReplacementId
        : existing?.confirmedReplacementId || null,
      reviewedAt: record.reviewedAt !== undefined
        ? record.reviewedAt
        : record.confirmedReplacementId !== undefined && !record.confirmedReplacementId
          ? null
          : existing?.confirmedReplacementId
            ? existing?.reviewedAt || null
            : null,
    };
    if (!next.pendingReplacementId && !next.confirmedReplacementId) {
      state.recoveryBySession.delete(sessionId);
    } else {
      state.recoveryBySession.set(sessionId, next);
    }
    persistRuns(true);
  }

  function clearRecovery(sessionId, requestId = null) {
    const current = state.recoveryBySession.get(sessionId);
    if (!current) return;
    if (requestId && current.requestId !== requestId) return;
    state.recoveryBySession.delete(sessionId);
    persistRuns(true);
  }

  function validReplacementId(value) {
    const id = String(value || '').trim();
    return id && id.length <= 250 ? id : '';
  }

  function stableReplacementId(sessionId, requestId, suggested = null) {
    const current = state.recoveryBySession.get(sessionId);
    const existing = current?.requestId === requestId ? current.pendingReplacementId || null : null;
    let candidate = existing || validReplacementId(suggested) || randomId('req_recovery');
    if (candidate === requestId) candidate = randomId('req_recovery');
    if (candidate.length > 250) candidate = candidate.slice(0, 250);
    if (candidate === requestId) candidate = randomId('req_recovery').slice(0, 250);
    if (!existing) {
      rememberRecovery(sessionId, { requestId, pendingReplacementId: candidate });
    }
    return candidate;
  }

  function completeAckReceipt(data, requestId, replacementId) {
    const checks = [
      data?.acknowledged === true,
      data?.side_effects_verified === false,
      data?.history_reviewed === true,
      data?.tool_evidence_reviewed === true,
      data?.workspace_reviewed === true,
      data?.external_systems_reviewed === true,
    ];
    return checks.every(Boolean)
      && !!validReplacementId(replacementId)
      && replacementId !== requestId;
  }

  function rememberRun(sessionId, record, options = {}) {
    const next = {
      requestId: record?.requestId || record?.request_id || null,
      runId: record?.runId || record?.run_id || null,
      status: record?.status || null,
      reviewedAt: record?.reviewedAt || record?.reviewed_at || null,
      replacementRequestId: record?.replacementRequestId || record?.recovery_replacement_request_id || null,
    };
    if (!next.requestId && !next.runId) return;
    const previous = state.latestRunBySession.get(sessionId);
    const recovery = state.recoveryBySession.get(sessionId);
    const confirmedReplacement = recovery?.confirmedReplacementId || null;
    const sameRun = previous && next.requestId && previous.requestId === next.requestId;
    const confirmedReplacementRun = !!next.requestId && next.requestId === confirmedReplacement;
    const allowReplace = options.replace === true || next.status === 'running' || confirmedReplacementRun;
    if (previous && previous.requestId && next.requestId && !sameRun && !allowReplace) return;
    const merged = { ...(previous || {}), ...next };
    if (next.runId && next.requestId) state.runRequestByRun.set(next.runId, next.requestId);
    if (next.requestId && next.runId) state.runIdByRequest.set(next.requestId, next.runId);
    const unchanged = previous
      && previous.requestId === merged.requestId
      && previous.runId === merged.runId
      && previous.status === merged.status
      && previous.reviewedAt === merged.reviewedAt
      && previous.replacementRequestId === merged.replacementRequestId;
    state.latestRunBySession.set(sessionId, merged);
    if (unchanged) {
      // Streaming deltas keep reporting the same running mapping; avoid an
      // unnecessary trailing localStorage write when nothing changed.
      if (options.replace === true) persistRuns(true);
      return;
    }
    const terminal = ['succeeded', 'failed', 'cancelled', 'interrupted', 'unknown'].includes(next.status);
    persistRuns(terminal || options.replace === true);
  }

  function rememberRunMapping(sessionId, requestId, runId, status, options = {}) {
    const recovery = state.recoveryBySession.get(sessionId);
    const previous = state.latestRunBySession.get(sessionId);
    const runRequest = runId ? state.runRequestByRun.get(runId) : null;
    const replayedOldRun = options.submitted !== true && status !== 'running'
      && !!previous?.requestId && !!requestId
      && requestId !== previous.requestId
      && !!runRequest && runRequest === requestId;
    if (replayedOldRun) return;
    const consumesRecovery = options.submitted === true
      && !!requestId && !!recovery?.confirmedReplacementId
      && recovery.confirmedReplacementId === requestId
      && recovery.requestId !== requestId
      && options.recoveringRequestId === recovery.requestId;
    if (consumesRecovery) {
      clearRecovery(sessionId, recovery.requestId);
    }
    rememberRun(sessionId, {
      requestId,
      runId,
      status,
      reviewedAt: null,
      replacementRequestId: null,
    }, { replace: consumesRecovery || options.submitted === true });
  }

  function requestIdForRun(runId) {
    return runId ? state.runRequestByRun.get(runId) || null : null;
  }

  function runIdForRequest(requestId) {
    return requestId ? state.runIdByRequest.get(requestId) || null : null;
  }

  function randomId(prefix) {
    try {
      if (globalThis.crypto?.randomUUID) return `${prefix}_${crypto.randomUUID()}`;
    } catch (_) {}
    return `${prefix}_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`;
  }

  function normalizeWorkspacePath(path) {
    const value = String(path || '').trim();
    if (!value) return '';
    return value.replace(/\\/g, '/').replace(/\/+$/, '') || '/';
  }

  async function workspaceIdForPath(path) {
    const normalized = normalizeWorkspacePath(path);
    if (!normalized) return '';
    const cached = state.workspacePaths.get(normalized);
    if (cached) return cached;
    let hex = '';
    try {
      if (globalThis.crypto?.subtle) {
        const digest = await crypto.subtle.digest('SHA-256', encoder.encode(normalized));
        hex = [...new Uint8Array(digest)].map(byte => byte.toString(16).padStart(2, '0')).join('');
      }
    } catch (_) {}
    if (!hex) {
      let hash = 2166136261;
      for (let i = 0; i < normalized.length; i += 1) {
        hash ^= normalized.charCodeAt(i);
        hash = Math.imul(hash, 16777619);
      }
      hex = (hash >>> 0).toString(16).padStart(8, '0').repeat(6);
    }
    const id = `ws_${hex.slice(0, 24)}`;
    state.workspacePaths.set(normalized, id);
    return id;
  }

  function localWorkspaces() {
    const stored = readJson(WORKSPACE_KEY, []);
    const entries = Array.isArray(stored) ? stored : [];
    const seen = new Set();
    state.workspaces = entries
      .map(item => ({ ...item, path: normalizeWorkspacePath(item?.path) }))
      .filter(item => {
        if (!item.path || seen.has(item.path)) return false;
        seen.add(item.path);
        return true;
      });
    return state.workspaces;
  }

  function saveLocalWorkspaces(entries) {
    state.workspaces = entries;
    writeJson(WORKSPACE_KEY, entries.map(item => ({ id: item.id, name: item.name, path: item.path })));
  }

  function sideSessions() {
    const stored = readJson(SIDE_SESSIONS_KEY, []);
    const entries = Array.isArray(stored) ? stored : [];
    return entries
      .map(entry => (typeof entry === 'string'
        ? { id: entry, parentThreadId: null }
        : { id: String(entry?.id ?? ''), parentThreadId: entry?.parentThreadId ? String(entry.parentThreadId) : null }))
      .filter(entry => entry.id);
  }

  function sideSessionIds() {
    return new Set(sideSessions().map(entry => entry.id));
  }

  function rememberSideSession(id, parentThreadId = null) {
    if (!id) return;
    const entries = sideSessions().filter(entry => entry.id !== String(id));
    entries.push({
      id: String(id),
      parentThreadId: parentThreadId ? String(parentThreadId) : null,
    });
    writeJson(SIDE_SESSIONS_KEY, entries.slice(-100));
  }

  function jsonResponse(value, status = 200, headers = {}) {
    return new Response(JSON.stringify(value), {
      status,
      headers: { 'Content-Type': 'application/json; charset=utf-8', ...headers },
    });
  }

  function errorResponse(status, message, code) {
    return jsonResponse({ error: message, ...(code ? { code } : {}) }, status);
  }

  function localConnector() {
    return [{
      id: LOCAL_ID,
      name: '本机电脑',
      status: 'active',
      online: true,
      capabilities: ['sessions.read', 'sessions.create', 'runs.status', 'events.history',
        'runs.cancel_by_request', 'runs.model', 'sessions.permission', 'sessions.mode',
        'workspaces', 'daemon.status', 'recap.events', 'recap.runs',
        'files.read', 'files.write', 'processes.read', 'processes.kill', 'terminal.pty'],
      supportsRecap: true,
      supportsModelPin: true,
    }];
  }

  function combinedModelId(provider, model) {
    if (!provider && !model) return '';
    if (!provider) return String(model);
    return `${provider}::${model || ''}`;
  }

  function splitModelId(value) {
    const raw = String(value || '').trim();
    if (!raw) return {};
    const index = raw.indexOf('::');
    if (index === -1) return { model: raw };
    return { provider: raw.slice(0, index), model: raw.slice(index + 2) };
  }

  function permissionLabel(value) {
    const text = String(value || '').trim().toLowerCase();
    if (text === 'plan' || text === 'read-only' || text === 'readonly' || text === 'ro') return 'plan';
    if (text === 'accept' || text === 'acceptedits' || text === 'auto-edit' || text === 'autoedit' || text === 'edit' || text === 'accept-edits' || text === 'edits') return 'acceptEdits';
    if (text === 'default' || text === 'ask' || text === 'normal' || text === 'confirm') return 'default';
    if (text === 'bypasspermissions' || text === 'bypass' || text === 'yolo' || text === 'full-access' || text === 'always-approve' || text === 'yes') return 'bypassPermissions';
    return 'auto';
  }

  function canonicalPermission(value) {
    const raw = String(value || '').trim();
    return ['plan', 'default', 'acceptEdits', 'auto', 'bypassPermissions'].includes(raw)
      ? raw
      : permissionLabel(raw);
  }

  function mapRunStatus(status) {
    if (status === 'completed') return 'succeeded';
    if (status === 'paused') return 'cancelled';
    return status;
  }

  function mapAttachment(item) {
    if (!item || typeof item !== 'object') return item;
    const id = item.id == null ? '' : String(item.id);
    return {
      ...item,
      id,
      filename: item.filename || item.name || '',
      bytes: Number(item.bytes ?? item.byte_size ?? 0),
      byte_size: Number(item.byte_size ?? item.bytes ?? 0),
    };
  }

  function transcriptMessages(session) {
    const out = [];
    const items = Array.isArray(session?.transcript) ? session.transcript : [];
    let toolGroupIndex = 0;
    for (const item of items) {
      if (!item || typeof item !== 'object') continue;
      const kind = String(item.kind || '');
      if (kind === 'tools') {
        const calls = Array.isArray(item.details?.calls) ? item.details.calls : [];
        const groupId = `${session.id || 'session'}:${toolGroupIndex++}`;
        if (!calls.length) {
          out.push({
            role: 'tool',
            tool_name: 'tool',
            tool_call_id: groupId,
            tool_calls: { status: 'succeeded', arguments: null },
            content: String(item.text || ''),
            ...(Array.isArray(item.attachments) && item.attachments.length
              ? { attachments: item.attachments.map(mapAttachment) }
              : {}),
          });
        } else {
          const groupAttachments = Array.isArray(item.attachments) ? item.attachments.map(mapAttachment) : [];
          const groupSummary = String(item.text || '');
          calls.forEach((call, index) => {
            out.push({
              role: 'tool',
              tool_name: call?.name || 'tool',
              tool_call_id: `${groupId}:${index}`,
              tool_calls: { status: call?.status || 'succeeded', arguments: null },
              content: calls.length === 1 ? groupSummary : String(call?.summary || call?.text || groupSummary),
              ...(groupAttachments.length ? { attachments: groupAttachments } : {}),
            });
          });
        }
        continue;
      }
      // Program-based interfaces are rendered in place from the ```blora-ui
      // fence inside the assistant message; showing the ui row too would
      // duplicate the answer.
      if (kind === 'ui' && item.details?.document?.program) continue;
      if (kind === 'ui' && item.details?.type === 'ui' && item.details.document?.program) continue;
      let role = 'system';
      if (kind === 'user') role = 'user';
      else if (kind === 'assistant') role = 'assistant';
      else if (kind === 'reasoning') role = 'reasoning';
      else if (kind === 'question' || kind.startsWith('question.')) role = 'system';
      else if (kind === 'ui' || kind === 'routing') role = 'system';
      const message = { role, content: String(item.text || '') };
      if (Array.isArray(item.attachments) && item.attachments.length) message.attachments = item.attachments.map(mapAttachment);
      out.push(message);
    }
    if (session?.live_assistant_text) {
      const last = out[out.length - 1];
      if (last?.role === 'assistant') last.content = String(session.live_assistant_text);
      else out.push({ role: 'assistant', content: String(session.live_assistant_text) });
    }
    if (session?.recap && session.recap.status === 'paused' && session.recap.summary) {
      out.push({
        role: 'recap',
        content: String(session.recap.summary),
        tool_calls: {
          status: 'paused',
          cycle: session.recap.cycle || 0,
          neededFromUser: session.recap.needed_from_user || null,
          reasons: Array.isArray(session.recap.reasons) ? session.recap.reasons : [],
          evidence: Array.isArray(session.recap.evidence) ? session.recap.evidence : [],
        },
      });
    }
    return out;
  }

  function sessionPlan(session) {
    const steps = Array.isArray(session?.plan) ? session.plan : [];
    if (!steps.length && !session?.plan_note) return null;
    return { steps, note: session.plan_note || null };
  }

  async function nativeJson(path, options) {
    const response = await nativeFetch(path, { credentials: 'same-origin', ...(options || {}) });
    const text = await response.text().catch(() => '');
    let data = {};
    if (text) {
      try {
        data = JSON.parse(text);
      } catch (_) {
        // Rejected requests (for example an invalid query string) may return a
        // plain-text body. Keep it as the error message instead of dropping it.
        data = response.ok ? {} : {
          error: text.trim().slice(0, 500) || `${response.status} ${response.statusText || ''}`.trim(),
        };
      }
    } else if (!response.ok) {
      data = { error: `${response.status} ${response.statusText || ''}`.trim() };
    }
    return { response, data };
  }

  async function resolveWorkspace(workspaceId) {
    if (!workspaceId) return '';
    const id = String(workspaceId);
    for (const item of localWorkspaces()) {
      if (item.id === id) return item.path;
    }
    const { response, data } = await nativeJson('/api/sessions');
    if (response.ok && Array.isArray(data)) {
      for (const session of data) {
        if (await workspaceIdForPath(session.workspace_path) === id) return session.workspace_path;
      }
    }
    return '';
  }

  async function threadFromSession(sessionId) {
    const { response, data: session } = await nativeJson(`/api/sessions/${encodeURIComponent(sessionId)}`);
    if (!response.ok) return { response, thread: null, session: null };
    const workspaceId = await workspaceIdForPath(session.workspace_path);
    const remembered = state.latestRunBySession.get(sessionId) || {};
    let recovery = state.recoveryBySession.get(sessionId) || null;
    let requestId = session.interrupted_request_id || remembered.requestId || null;
    let runId = requestId === remembered.requestId
      ? (remembered.runId || runIdForRequest(requestId))
      : runIdForRequest(requestId);
    let status = requestId === remembered.requestId ? remembered.status : null;
    const confirmedReplacement = session.interrupted_request_id
      ? validReplacementId(session.recovery_replacement_request_id) || null
      : null;
    if (session.interrupted_request_id) {
      status = 'interrupted';
      if (confirmedReplacement) {
        const previousRecovery = recovery;
        const reviewedAt = new Date().toISOString();
        rememberRecovery(sessionId, {
          requestId,
          pendingReplacementId: previousRecovery?.requestId === requestId
            ? previousRecovery.pendingReplacementId || confirmedReplacement
            : confirmedReplacement,
          confirmedReplacementId: confirmedReplacement,
          reviewedAt: previousRecovery?.requestId === requestId && previousRecovery.confirmedReplacementId === confirmedReplacement
            ? previousRecovery.reviewedAt || reviewedAt
            : reviewedAt,
        });
        recovery = state.recoveryBySession.get(sessionId) || null;
        } else if (recovery && recovery.requestId !== requestId) {
          clearRecovery(sessionId);
          recovery = null;
        } else if (recovery?.confirmedReplacementId) {
          // The server snapshot is authoritative: without a persisted ack, a
          // stale local confirmation must not unlock the interrupted session.
          rememberRecovery(sessionId, {
            requestId,
            pendingReplacementId: recovery.pendingReplacementId || null,
            confirmedReplacementId: null,
            reviewedAt: null,
          });
          recovery = state.recoveryBySession.get(sessionId) || null;
      }
    } else {
      if (session.run_status) status = mapRunStatus(session.run_status);
      else if (status === 'interrupted') status = null;
      clearRecovery(sessionId);
      recovery = null;
    }
    if (requestId && !runId) runId = runIdForRequest(requestId);
    if (!requestId && runId) requestId = requestIdForRun(runId);
    if (requestId) {
      if (session.interrupted_request_id || requestId === remembered.requestId || !remembered.requestId) {
        rememberRun(sessionId, {
          requestId,
          runId,
          status,
          reviewedAt: recovery?.confirmedReplacementId ? recovery.reviewedAt : null,
          replacementRequestId: recovery?.confirmedReplacementId || null,
        }, { replace: session.interrupted_request_id === requestId || requestId === remembered.requestId });
      }
    } else if (remembered.requestId) {
      clearRecovery(sessionId);
      state.latestRunBySession.delete(sessionId);
      persistRuns(true);
      recovery = null;
    }
    const latestRun = requestId && status ? {
      request_id: requestId,
      run_id: runId || null,
      status: status === 'interrupted' && !session.interrupted_request_id ? 'unknown' : status,
      reviewed_at: recovery?.confirmedReplacementId ? recovery.reviewedAt : null,
      recovery_replacement_request_id: recovery?.confirmedReplacementId || null,
    } : null;
    return {
      response,
      session,
      thread: {
        id: session.id,
        connectorId: LOCAL_ID,
        daemonSessionId: session.id,
        workspaceId,
        workspacePath: session.workspace_path,
        title: session.title || '',
        modelId: combinedModelId(session.provider, session.model),
        permissionMode: permissionLabel(session.permission_mode || 'auto'),
        agentMode: session.mode || 'code',
        connectorSequence: Number(session.last_sequence || 0),
        messages: transcriptMessages(session),
        plan: sessionPlan(session),
        latestRun,
        updated_at: session.updated_at || null,
        status: session.status || 'idle',
        running: session.run_status === 'running',
        recap: session.recap || null,
        pendingInput: session.pending_input || null,
        recovery: recovery?.requestId === requestId ? {
          requestId: recovery.requestId,
          pendingReplacementRequestId: recovery.pendingReplacementId || null,
          confirmedReplacementRequestId: recovery.confirmedReplacementId || null,
          reviewedAt: recovery.reviewedAt || null,
        } : null,
      },
    };
  }

  async function threadSummary(session) {
    const workspaceId = await workspaceIdForPath(session.workspace_path);
    return {
      id: session.id,
      connectorId: LOCAL_ID,
      daemonSessionId: session.id,
      workspaceId,
      workspacePath: session.workspace_path,
      title: session.title || '',
      parent_session_id: session.parent_session_id || null,
      has_user_input: session.has_user_input === true,
      mode: session.mode || 'code',
      agentMode: session.mode || 'code',
      status: session.status || 'idle',
      running: session.run_status === 'running',
      runStatus: session.run_status || null,
      updated_at: session.updated_at || null,
      lastSequence: Number(session.last_sequence || 0),
      connectorSequence: Number(session.last_sequence || 0),
    };
  }

  function isInternalChildSession(row) {
    if (!row || !row.parent_session_id) return false;
    const title = String(row.title ?? '').trim();
    return !title || title.startsWith('[recap') || title.startsWith('subagent:') || title.startsWith('[group-lane]');
  }

  async function handleThreads(pathname, url, method, body, signal) {
    if (pathname === '/api/connectors/threads') {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      if (url.searchParams.get('kind') === 'side') {
        const parent = url.searchParams.get('parentThreadId') || '';
        if (!parent) return jsonResponse([]);
        const { response, data } = await nativeJson('/api/sessions?include_children=true&include_side=true');
        if (!response.ok) return jsonResponse(data, response.status);
        const all = Array.isArray(data) ? data : [];
        const tracked = sideSessions()
          .filter(entry => entry.parentThreadId === parent)
          .map(entry => entry.id);
        const byId = new Map(all.map(row => [String(row?.id ?? ''), row]));
        const rows = tracked.map(id => byId.get(id)).filter(Boolean);
        return jsonResponse(await Promise.all(rows.map(threadSummary)));
      }
      // Match TUI: include child rows from the API so user-facing forks stay
      // visible, and hide only internal recap/subagent child sessions.
      const { response, data } = await nativeJson('/api/sessions?include_children=true');
      if (!response.ok) return jsonResponse(data, response.status);
      const all = Array.isArray(data) ? data : [];
      const sideIds = sideSessionIds();
      const rows = all.filter(row =>
        !sideIds.has(String(row?.id ?? '')) && !isInternalChildSession(row)
      );
      return jsonResponse(await Promise.all(rows.map(threadSummary)));
    }
    const threadMatch = pathname.match(/^\/api\/connectors\/threads\/([^/]+)(?:\/(.*))?$/);
    if (!threadMatch) return null;
    const threadId = decodeURIComponent(threadMatch[1]);
    const rest = threadMatch[2] || '';
    if (!rest) {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      const { response, thread } = await threadFromSession(threadId);
      if (!response.ok) return jsonResponse(thread || { error: 'session not found' }, response.status);
      return jsonResponse(thread);
    }
    if (rest === 'permission') {
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const permission = canonicalPermission(body?.permission_mode ?? body?.permission ?? 'auto');
      const confirmed = body?.confirmed === true;
      if (permission === 'bypassPermissions' && !confirmed) {
        return errorResponse(400, 'confirmed: true is required for bypassPermissions', 'confirmation_required');
      }
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/permission`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          permission_mode: permission,
          ...(confirmed ? { confirmed: true } : {}),
          ...(body?.expected_sequence != null ? { expected_sequence: body.expected_sequence } : {}),
        }),
      });
      return jsonResponse(result.data, result.response.status);
    }
    if (rest === 'mode') {
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/mode`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          mode: body?.mode || 'code',
          ...(body?.expected_sequence != null ? { expected_sequence: body.expected_sequence } : {}),
        }),
      });
      return jsonResponse(result.data, result.response.status);
    }
    if (rest === 'title') {
      if (method !== 'PUT' && method !== 'PATCH') return errorResponse(405, 'method not allowed');
      return errorResponse(501, '本机模式不支持重命名会话');
    }
    if (rest === 'inputs') {
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const { response: sessionResponse, data: session } = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}`);
      if (!sessionResponse.ok) return jsonResponse(session, sessionResponse.status);
      if (session?.interrupted_request_id) {
        return errorResponse(409, '中断会话需先完成人工核查，才能继续提交输入', 'recovery_required');
      }
      const mode = body?.mode === 'follow_up' ? 'follow_up' : 'steer';
      const payload = {
        text: String(body?.text || ''),
        mode,
        client_message_id: body?.client_message_id || randomId('msg'),
        attachments: Array.isArray(body?.attachments) ? body.attachments : [],
        confirmed: body?.confirmed === true,
      };
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/inputs`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      return jsonResponse(result.data, result.response.status);
    }
    if (rest === 'pending') {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      const [approvalsResult, sessionResult] = await Promise.all([
        nativeJson(`/api/approvals?session=${encodeURIComponent(threadId)}`),
        nativeJson(`/api/sessions/${encodeURIComponent(threadId)}`),
      ]);
      if (!sessionResult.response.ok) return jsonResponse(sessionResult.data, sessionResult.response.status);
      const approvals = approvalsResult.response.ok && Array.isArray(approvalsResult.data)
        ? approvalsResult.data.map(item => ({
          approvalId: String(item.id),
          sessionId: item.session_id || threadId,
          runId: item.run_id || null,
          capability: item.capability || '',
          summary: item.summary || '',
        }))
        : [];
      const pending = sessionResult.data?.pending_input;
      const inputs = pending ? [{
        inputRequestId: pending.request_id,
        sessionId: threadId,
        runId: pending.run_id || null,
        question: pending.question || '',
        options: Array.isArray(pending.options) ? pending.options : [],
        questions: Array.isArray(pending.questions) ? pending.questions : [],
      }] : [];
      const recap = sessionResult.data?.recap && sessionResult.data.recap.status === 'paused' ? {
        status: sessionResult.data.recap.status,
        summary: sessionResult.data.recap.summary || '',
        neededFromUser: sessionResult.data.recap.needed_from_user || null,
        runId: sessionResult.data.recap.run_id || null,
        cycle: sessionResult.data.recap.cycle || 0,
      } : null;
      return jsonResponse({ approvals, inputs, recap });
    }
    const pendingApproval = rest.match(/^pending\/([^/]+)\/approval$/);
    if (pendingApproval) {
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const approvalId = decodeURIComponent(pendingApproval[1]);
      const result = await nativeJson(`/api/approvals/${encodeURIComponent(approvalId)}/resolve`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ allow: body?.allow === true }),
      });
      return jsonResponse(result.data, result.response.status);
    }
    const pendingInput = rest.match(/^pending\/([^/]+)\/input$/);
    if (pendingInput) {
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const inputRequestId = decodeURIComponent(pendingInput[1]);
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/input`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ request_id: inputRequestId, answer: String(body?.answer || '') }),
      });
      return jsonResponse(result.data, result.response.status);
    }
    if (rest === 'runs') {
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const { response: sessionResponse, data: session } = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}`);
      if (!sessionResponse.ok) return jsonResponse(session, sessionResponse.status);
      let requestId = body?.requestId || body?.request_id || randomId('req');
      const interruptedRequestId = session?.interrupted_request_id || null;
      if (interruptedRequestId) {
        const recovery = state.recoveryBySession.get(threadId);
        const confirmedReplacementId = recovery?.requestId === interruptedRequestId
          ? recovery.confirmedReplacementId || null
          : null;
        if (!confirmedReplacementId) {
          return errorResponse(409, '中断结果未知，请先完成人工核查', 'recovery_required');
        }
        if (requestId !== confirmedReplacementId) {
          return errorResponse(409, '中断后必须使用已确认的替换请求 ID', 'recovery_request_mismatch');
        }
      }
      const permission = body?.permission ?? body?.permission_mode;
      const model = splitModelId(body?.model);
      const confirmed = body?.confirmed === true;
      const payload = {
        prompt: String(body?.prompt || ''),
        request_id: requestId,
        confirmed,
        ...(permission ? { permission_mode: canonicalPermission(permission) } : {}),
        ...(model.provider ? { provider: model.provider } : {}),
        ...(model.model ? { model: model.model } : {}),
        ...(Array.isArray(body?.attachments) ? { attachments: body.attachments } : {}),
        ...(body?.worktree === true ? { worktree: true } : {}),
        ...(body?.output_schema != null ? { output_schema: body.output_schema } : {}),
      };
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/runs`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      if (!result.response.ok) return jsonResponse(result.data, result.response.status);
      const runId = result.data?.run_id || null;
      const status = mapRunStatus(result.data?.status === 'accepted' ? 'running' : result.data?.status);
      const acceptedRequestId = result.data?.request_id || requestId;
      const recovery = state.recoveryBySession.get(threadId);
      const confirmedReplacement = interruptedRequestId && requestId === recovery?.confirmedReplacementId
        && acceptedRequestId === recovery.confirmedReplacementId
        ? recovery
        : null;
      rememberRunMapping(threadId, acceptedRequestId, runId, status, {
        submitted: true,
        recoveringRequestId: interruptedRequestId,
      });
      if (confirmedReplacement && state.recoveryBySession.get(threadId) === confirmedReplacement) {
        clearRecovery(threadId, confirmedReplacement.requestId);
      }
      return jsonResponse({
        sessionId: threadId,
        requestId: acceptedRequestId,
        runId,
        status,
      }, 202);
    }
    if (rest === 'recovery') {
      if (method === 'GET') {
        const { response: sessionResponse, data: session } = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}`);
        if (!sessionResponse.ok) return jsonResponse(session, sessionResponse.status);
        const remembered = state.latestRunBySession.get(threadId) || {};
        const requestId = session.interrupted_request_id || remembered.requestId || null;
        if (!requestId) {
          return jsonResponse({
            sessionId: threadId,
            requestId: null,
            status: session.run_status || null,
            recoveryReplacementRequestId: null,
            recoveryPendingReplacementRequestId: null,
            recoveryGuidance: null,
          });
        }
        const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/runs/${encodeURIComponent(requestId)}`);
        if (!result.response.ok) return jsonResponse(result.data, result.response.status);
        const status = mapRunStatus(result.data.status);
        const confirmedReplacementId = validReplacementId(result.data.recovery_replacement_request_id) || null;
        const recovery = state.recoveryBySession.get(threadId);
        const recoveryForRequest = recovery?.requestId === requestId ? recovery : null;
        if (status === 'interrupted' && confirmedReplacementId) {
          rememberRecovery(threadId, {
            requestId,
            pendingReplacementId: recoveryForRequest?.pendingReplacementId || confirmedReplacementId,
            confirmedReplacementId,
            reviewedAt: recoveryForRequest?.confirmedReplacementId === confirmedReplacementId
              ? recoveryForRequest.reviewedAt || new Date().toISOString()
              : new Date().toISOString(),
          });
        } else if (status === 'interrupted' && recoveryForRequest?.confirmedReplacementId) {
          rememberRecovery(threadId, {
            requestId,
            pendingReplacementId: recoveryForRequest.pendingReplacementId || null,
            confirmedReplacementId: null,
            reviewedAt: null,
          });
        }
        const saved = state.recoveryBySession.get(threadId);
        const savedForRequest = saved?.requestId === requestId ? saved : null;
        return jsonResponse({
          sessionId: threadId,
          requestId,
          runId: result.data.run_id || null,
          status,
          reviewedAt: status === 'interrupted' && savedForRequest?.confirmedReplacementId
            ? savedForRequest.reviewedAt || null
            : null,
          recoveryReplacementRequestId: savedForRequest?.confirmedReplacementId || null,
          recoveryPendingReplacementRequestId: savedForRequest?.pendingReplacementId || null,
          recoveryGuidance: result.data.recovery_guidance || null,
        });
      }
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const requestId = String(body?.requestId || body?.request_id || '').trim();
      if (!requestId) return errorResponse(400, 'requestId is required', 'invalid_request_id');
      const flags = {
        historyReviewed: body?.historyReviewed === true || body?.history_reviewed === true,
        toolEvidenceReviewed: body?.toolEvidenceReviewed === true || body?.tool_evidence_reviewed === true,
        workspaceReviewed: body?.workspaceReviewed === true || body?.workspace_reviewed === true,
        externalSystemsReviewed: body?.externalSystemsReviewed === true || body?.external_systems_reviewed === true,
      };
      if (!Object.values(flags).every(Boolean)) {
        return errorResponse(400, '四项人工核查声明必须全部勾选', 'recovery_checklist_incomplete');
      }
      const { response: sessionResponse, data: session } = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}`);
      if (!sessionResponse.ok) return jsonResponse(session, sessionResponse.status);
      if (session?.interrupted_request_id !== requestId) {
        return errorResponse(409, '当前会话没有匹配的中断请求', 'recovery_required');
      }
      const existing = state.recoveryBySession.get(threadId);
      const suggested = body?.replacementRequestId || body?.replacement_request_id || null;
      let replacementRequestId = existing?.requestId === requestId
        ? existing.confirmedReplacementId || existing.pendingReplacementId || null
        : null;
      if (replacementRequestId && validReplacementId(suggested) && suggested !== replacementRequestId) {
        return errorResponse(409, '替换请求 ID 已与本会话中断恢复绑定', 'recovery_request_mismatch');
      }
      replacementRequestId = replacementRequestId || stableReplacementId(threadId, requestId, suggested);
      if (existing?.requestId === requestId && existing.confirmedReplacementId === replacementRequestId) {
        const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/runs/${encodeURIComponent(requestId)}`);
        return jsonResponse({
          sessionId: threadId,
          requestId,
          replacementRequestId,
          reviewedAt: existing.reviewedAt || new Date().toISOString(),
          acknowledged: true,
          sideEffectsVerified: false,
          recoveryGuidance: result.response.ok ? result.data.recovery_guidance || null : null,
        });
      }
      const lease = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/clients`, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}',
      });
      if (!lease.response.ok) return jsonResponse(lease.data, lease.response.status);
      const clientId = String(lease.data?.client_id || '').trim();
      if (!clientId) return errorResponse(502, '无法获取会话租约', 'recovery_lease_failed');
      const ack = await nativeJson(
        `/api/sessions/${encodeURIComponent(threadId)}/runs/${encodeURIComponent(requestId)}/recovery-ack`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            client_id: clientId,
            replacement_request_id: replacementRequestId,
            history_reviewed: flags.historyReviewed,
            tool_evidence_reviewed: flags.toolEvidenceReviewed,
            workspace_reviewed: flags.workspaceReviewed,
            external_systems_reviewed: flags.externalSystemsReviewed,
          }),
        },
      );
      if (!ack.response.ok) return jsonResponse(ack.data, ack.response.status);
      if (!completeAckReceipt(ack.data, requestId, replacementRequestId)) {
        return errorResponse(502, '服务端未返回完整恢复确认回执', 'recovery_receipt_incomplete');
      }
      const reviewedAt = new Date().toISOString();
      rememberRecovery(threadId, {
        requestId,
        pendingReplacementId: replacementRequestId,
        confirmedReplacementId: replacementRequestId,
        reviewedAt,
      });
      const statusResult = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/runs/${encodeURIComponent(requestId)}`);
      return jsonResponse({
        sessionId: threadId,
        requestId,
        replacementRequestId,
        reviewedAt,
        acknowledged: true,
        sideEffectsVerified: false,
        recoveryGuidance: statusResult.response.ok ? statusResult.data.recovery_guidance || null : null,
      });
    }
    const runMatch = rest.match(/^runs\/([^/]+)\/(status|cancel|review|retry)$/);
    if (runMatch) {
      const requestId = decodeURIComponent(runMatch[1]);
      const action = runMatch[2];
      if (action === 'status') {
        if (method !== 'GET') return errorResponse(405, 'method not allowed');
        const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/runs/${encodeURIComponent(requestId)}`);
        if (!result.response.ok) return jsonResponse(result.data, result.response.status);
        const status = mapRunStatus(result.data.status);
        const remembered = state.latestRunBySession.get(threadId);
        let recovery = state.recoveryBySession.get(threadId);
        let confirmedReplacementId = validReplacementId(result.data.recovery_replacement_request_id) || null;
        const currentRequestId = result.data.request_id || requestId;
        if (status === 'interrupted') {
          if (confirmedReplacementId) {
            rememberRecovery(threadId, {
              requestId: currentRequestId,
              pendingReplacementId: recovery?.requestId === currentRequestId
                ? recovery.pendingReplacementId || confirmedReplacementId
                : confirmedReplacementId,
              confirmedReplacementId,
              reviewedAt: recovery?.requestId === currentRequestId && recovery.confirmedReplacementId === confirmedReplacementId
                ? recovery.reviewedAt || new Date().toISOString()
                : new Date().toISOString(),
            });
            recovery = state.recoveryBySession.get(threadId);
          } else if (recovery?.requestId === currentRequestId && recovery.confirmedReplacementId) {
            rememberRecovery(threadId, {
              requestId: currentRequestId,
              pendingReplacementId: recovery.pendingReplacementId || null,
              confirmedReplacementId: null,
              reviewedAt: null,
            });
            recovery = state.recoveryBySession.get(threadId);
            confirmedReplacementId = null;
          } else if (recovery && recovery.requestId !== currentRequestId) {
            clearRecovery(threadId, recovery.requestId);
            recovery = null;
            confirmedReplacementId = null;
          } else {
            confirmedReplacementId = null;
          }
        } else {
          if (status !== 'running') clearRecovery(threadId, currentRequestId);
          recovery = state.recoveryBySession.get(threadId);
          confirmedReplacementId = null;
        }
        const rememberedReviewedAt = status === 'interrupted' && recovery?.confirmedReplacementId
          ? recovery.reviewedAt || new Date().toISOString()
          : null;
        rememberRun(threadId, {
          requestId: currentRequestId,
          runId: result.data.run_id || runIdForRequest(requestId),
          status,
          reviewedAt: rememberedReviewedAt,
          replacementRequestId: confirmedReplacementId,
        });
        return jsonResponse({
          sessionId: result.data.session_id || threadId,
          requestId: currentRequestId,
          runId: result.data.run_id || null,
          status,
          reviewedAt: rememberedReviewedAt,
          recoveryReplacementRequestId: confirmedReplacementId,
          recoveryGuidance: result.data.recovery_guidance || null,
          recoveryPendingReplacementRequestId: recovery?.requestId === currentRequestId
            ? recovery.pendingReplacementId || null
            : null,
        });
      }
      if (action === 'cancel') {
        if (method !== 'POST') return errorResponse(405, 'method not allowed');
        const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/runs/${encodeURIComponent(requestId)}/cancel`, {
          method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}',
        });
        if (result.response.ok) {
          rememberRun(threadId, {
            requestId, runId: runIdForRequest(requestId), status: 'cancelled',
            reviewedAt: null, replacementRequestId: null,
          });
        }
        return jsonResponse(result.data, result.response.status);
      }
      return errorResponse(501, '本机模式不支持自动复核或自动重试，请先检查本机状态后手动继续。', 'unsupported_local_review');
    }
    if (rest === 'events') {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      const after = url.searchParams.get('after') || '0';
      return proxyEvents(threadId, after, signal);
    }
    if (rest === 'attachments' && method === 'POST') {
      const payload = {
        kind: body?.kind || 'file',
        mime: String(body?.mime || 'application/octet-stream'),
        ...(body?.name ? { name: String(body.name) } : {}),
        data: String(body?.data || ''),
      };
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/attachments`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
      return jsonResponse(result.data, result.response.status);
    }
    return handleWorkspaceAndProcesses(threadId, rest, url, method, body);
  }

  async function handleWorkspaceAndProcesses(threadId, rest, url, method, body) {
    if (rest === 'files') {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      const path = url.searchParams.get('path') || '';
      const result = await nativeJson(`/api/workspace/list?session=${encodeURIComponent(threadId)}&path=${encodeURIComponent(path)}`);
      if (!result.response.ok) return jsonResponse(result.data, result.response.status);
      const entries = (Array.isArray(result.data.entries) ? result.data.entries : []).map((entry) => {
        const raw = typeof entry === 'string' ? entry : String(entry?.name || '');
        const directory = raw.endsWith('/');
        return { name: directory ? raw.replace(/\/+$/, '') : raw, directory };
      });
      return jsonResponse({ path: result.data.path || path, entries }, result.response.status);
    }
    if (rest === 'files/content') {
      if (method === 'GET') {
        const path = url.searchParams.get('path') || '';
        const result = await nativeJson(`/api/workspace/file?session=${encodeURIComponent(threadId)}&path=${encodeURIComponent(path)}&editable=true`);
        if (!result.response.ok) {
          const message = String(result.data?.error || '');
          if (result.response.status === 409 && /editor requires a UTF-8 text file up to 2 MiB|exceeds|too large/i.test(message)) {
            return errorResponse(409, 'editor requires a UTF-8 text file up to 2 MiB', 'stale_file');
          }
          return jsonResponse(result.data, result.response.status);
        }
        return jsonResponse(result.data, result.response.status);
      }
      if (method === 'PUT') {
        const result = await nativeJson('/api/workspace/file', {
          method: 'PUT', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            session: threadId,
            path: body?.path || '',
            contents: body?.contents ?? '',
            expected_revision: body?.expectedRevision ?? body?.expected_revision ?? '',
          }),
        });
        return jsonResponse(result.data, result.response.status);
      }
      return errorResponse(405, 'method not allowed');
    }
    if (rest === 'processes') {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      if (url.searchParams.get('all') === '1') {
        const result = await nativeJson('/api/processes');
        return jsonResponse(result.data, result.response.status);
      }
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/processes`);
      return jsonResponse(result.data, result.response.status);
    }
    const processMatch = rest.match(/^processes\/([^/]+)\/(output|kill)$/);
    if (processMatch) {
      const processId = decodeURIComponent(processMatch[1]);
      const action = processMatch[2];
      if (action === 'output') {
        if (method !== 'GET') return errorResponse(405, 'method not allowed');
        if (url.searchParams.get('all') === '1') {
          const result = await nativeJson(`/api/processes/${encodeURIComponent(processId)}/output`);
          return jsonResponse(result.data, result.response.status);
        }
        const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/processes/${encodeURIComponent(processId)}/output`);
        return jsonResponse(result.data, result.response.status);
      }
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      if (url.searchParams.get('all') === '1') {
        const result = await nativeJson(`/api/processes/${encodeURIComponent(processId)}/kill`, {
          method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}',
        });
        return jsonResponse(result.data, result.response.status);
      }
      const result = await nativeJson(`/api/sessions/${encodeURIComponent(threadId)}/processes/${encodeURIComponent(processId)}/kill`, {
        method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}',
      });
      return jsonResponse(result.data, result.response.status);
    }
    return null;
  }

  const NEEDS_PAYLOAD = new Set([
    'assistant.delta', 'assistant.message.completed', 'assistant.reasoning',
    'tool.requested', 'tool.started', 'tool.output', 'tool.completed', 'tool.failed',
    'plan.updated', 'user.input', 'permission.changed',
    'approval.requested', 'approval.resolved', 'input.requested', 'input.provided',
    'run.started', 'run.completed', 'run.failed', 'run.cancelled', 'run.paused',
    'run.recovery.acknowledged',
  ]);

  async function fetchHistoryPayload(sessionId, sequence) {
    try {
      const after = Math.max(0, Number(sequence || 0) - 1);
      const { response, data } = await nativeJson(`/api/sessions/${encodeURIComponent(sessionId)}/events/history?after=${after}&limit=1`);
      if (!response.ok) return null;
      const events = Array.isArray(data?.events) ? data.events : [];
      const found = events.find(item => Number(item.sequence) === Number(sequence)) || events[0];
      return found || null;
    } catch (_) {
      return null;
    }
  }

  async function normalizeServerEvent(sessionId, envelope) {
    if (!envelope || typeof envelope !== 'object') return null;
    const sequence = Number(envelope.sequence || 0);
    const canonical = envelope.canonical && typeof envelope.canonical === 'object'
      ? envelope.canonical
      : null;
    const type = String(canonical?.type || canonical?.event_type || envelope.type || envelope.event_type || '');
    if (!type || type === 'snapshot' || type === 'heartbeat') return null;
    let resolvedEnvelope = canonical || envelope;
    let payload = canonical ? (canonical.payload ?? envelope.payload) : envelope.payload;
    // The stream can be requested with canonical envelopes, which already
    // include the full payload and run id. Only fall back to a history lookup
    // for older/partial frames so streaming does not issue one HTTP request per
    // event.
    if ((payload == null || resolvedEnvelope.run_id == null || envelope.run_id == null)
      && NEEDS_PAYLOAD.has(type) && !canonical) {
      const historyEvent = await fetchHistoryPayload(sessionId, sequence);
      if (historyEvent) {
        resolvedEnvelope = historyEvent;
        if (payload == null) payload = historyEvent.payload;
      }
    }
    if (payload == null) payload = {};
    const runId = resolvedEnvelope.run_id || envelope.run_id || payload?.run_id || payload?.runId || null;
    const requestId = requestIdForRun(runId) || resolvedEnvelope.request_id || envelope.request_id || payload?.request_id || payload?.requestId || null;
    const statusByEvent = {
      'run.started': 'running',
      'run.completed': 'succeeded',
      'run.failed': 'failed',
      'run.paused': 'cancelled',
      'run.cancelled': 'cancelled',
      'run.interrupted': 'interrupted',
    };
    if (runId && requestId && type !== 'run.recovery.acknowledged') {
      rememberRunMapping(sessionId, requestId, runId, statusByEvent[type] || 'running');
    }
    const base = { sequence, sessionId, runId, requestId };
    if (type === 'run.started') return { kind: 'run.status', status: 'running', ...base };
    if (type === 'run.completed') return { kind: 'run.status', status: 'succeeded', ...base };
    if (type === 'run.failed') return { kind: 'run.status', status: 'failed', ...base };
    if (type === 'run.paused') return { kind: 'run.status', status: 'cancelled', ...base };
    if (type === 'run.cancelled' || type === 'run.interrupted') return { kind: 'run.status', status: type === 'run.interrupted' ? 'interrupted' : 'cancelled', ...base };
    if (type === 'permission.changed') {
      return {
        kind: 'permission.changed',
        permissionMode: canonicalPermission(payload.to || payload.permission_mode || payload.permission || ''),
        ...base,
      };
    }
    if (type === 'approval.requested') return {
      kind: 'approval.requested', approvalId: String(payload.approval_id || payload.id || payload.approvalId || ''),
      runId, requestId, capability: payload.capability || '', summary: payload.summary || '', ...base,
    };
    if (type === 'approval.resolved') return {
      kind: 'approval.resolved', approvalId: String(payload.approval_id || payload.id || payload.approvalId || ''), ...base,
    };
    if (type === 'input.requested') return {
      kind: 'input.requested', inputRequestId: String(payload.request_id || payload.inputRequestId || ''),
      runId, requestId, question: payload.question || '', options: Array.isArray(payload.options) ? payload.options : [],
      questions: Array.isArray(payload.questions) ? payload.questions : [], ...base,
    };
    if (type === 'input.provided' || type === 'input.resolved') return {
      kind: 'input.resolved', inputRequestId: String(payload.request_id || payload.inputRequestId || ''), ...base,
    };
    if (type === 'run.recovery.acknowledged') {
      return {
        kind: 'run.recovery.acknowledged',
        recoveryRequestId: String(payload.request_id || payload.requestId || requestId || ''),
        replacementRequestId: String(payload.replacement_request_id || payload.replacementRequestId || ''),
        sideEffectsVerified: payload.side_effects_verified === true,
        ...base,
      };
    }
    if (type.startsWith('recap.')) {
      return { kind: 'run.event', ...base, event: { type, payload, sequence } };
    }
    if (['assistant.delta', 'assistant.message.completed', 'assistant.reasoning', 'tool.requested', 'tool.started', 'tool.output', 'tool.completed', 'tool.failed', 'plan.updated', 'user.input'].includes(type)) {
      return { kind: 'run.event', ...base, event: { type, payload, sequence } };
    }
    return { kind: 'run.event', ...base, event: { type, payload, sequence } };
  }

  function proxyEvents(sessionId, after, signal) {
    let controllerRef = null;
    const upstreamAbort = new AbortController();
    const stream = new ReadableStream({
      start(controller) {
        controllerRef = controller;
      },
      cancel() {
        upstreamAbort.abort();
      },
    });
    const abortStream = () => {
      upstreamAbort.abort();
      try { controllerRef?.close(); } catch (_) {}
    };
    if (signal) {
      if (signal.aborted) abortStream();
      else signal.addEventListener('abort', abortStream, { once: true });
    }
    (async () => {
      try {
        const response = await nativeFetch(`/api/sessions/${encodeURIComponent(sessionId)}/events?after=${encodeURIComponent(after)}&canonical=true`, {
          credentials: 'same-origin',
          headers: { Accept: 'text/event-stream' },
          signal: upstreamAbort.signal,
        });
        if (!response.ok) {
          const data = await response.json().catch(() => ({}));
          controllerRef.enqueue(encoder.encode(`data: ${JSON.stringify({ kind: 'error', error: data.error || 'event stream failed' })}\n\n`));
          controllerRef.close();
          return;
        }
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let buffer = '';
        let sseEvent = '';
        let sseData = [];
        let chain = Promise.resolve();
        const emitSoon = (raw) => {
          chain = chain.then(async () => {
            let parsed;
            const split = raw.indexOf(':');
            const eventName = split >= 0 ? raw.slice(0, split).trim() : '';
            const dataText = split >= 0 ? raw.slice(split + 1) : raw;
            try { parsed = JSON.parse(dataText); } catch (_) { return; }
            if (eventName && parsed && typeof parsed === 'object' && !parsed.type && !parsed.event_type && !parsed.kind) {
              parsed.type = eventName;
            }
            const frame = await normalizeServerEvent(sessionId, parsed);
            if (frame) controllerRef.enqueue(encoder.encode(`data: ${JSON.stringify(frame)}\n\n`));
          }).catch(() => {});
        };
        const flushFrame = () => {
          if (!sseData.length) {
            sseEvent = '';
            return;
          }
          const raw = `${sseEvent && sseEvent !== 'message' ? `${sseEvent}:` : ''}${sseData.join('\n')}`;
          sseEvent = '';
          sseData = [];
          emitSoon(raw);
        };
        while (true) {
          const chunk = await reader.read();
          if (chunk.done) break;
          buffer += decoder.decode(chunk.value, { stream: true });
          const parts = buffer.split(/\r?\n\r?\n/);
          buffer = parts.pop() || '';
          for (const part of parts) {
            for (const rawLine of part.split(/\r?\n/)) {
              if (rawLine.startsWith('event:')) {
                sseEvent = rawLine.slice(6).trim();
              } else if (rawLine.startsWith('data:')) {
                sseData.push(rawLine.slice(rawLine.startsWith('data: ') ? 6 : 5));
              }
            }
            flushFrame();
          }
          await chain;
        }
        flushFrame();
        await chain;
        try { controllerRef.close(); } catch (_) {}
      } catch (error) {
        if (error?.name === 'AbortError') return;
        try {
          controllerRef.enqueue(encoder.encode(`data: ${JSON.stringify({ kind: 'error', error: error?.message || 'event stream failed' })}\n\n`));
          controllerRef.close();
        } catch (_) {}
      }
    })();
    return new Response(stream, {
      status: 200,
      headers: { 'Content-Type': 'text/event-stream; charset=utf-8', 'Cache-Control': 'no-cache' },
    });
  }

  async function listWorkspaces() {
    const directoryResult = await nativeJson('/api/directories');
    if (!directoryResult.response.ok) return directoryResult;
    const root = normalizeWorkspacePath(directoryResult.data.root || '');
    const sessionResult = await nativeJson('/api/sessions');
    const sessions = sessionResult.response.ok && Array.isArray(sessionResult.data) ? sessionResult.data : [];
    const paths = new Set();
    if (root) paths.add(root);
    for (const item of directoryResult.data.directories || []) if (item?.path) paths.add(normalizeWorkspacePath(item.path));
    for (const item of localWorkspaces()) paths.add(item.path);
    for (const item of sessions) if (item?.workspace_path) paths.add(normalizeWorkspacePath(item.workspace_path));
    const workspaces = [];
    for (const path of paths) {
      const id = await workspaceIdForPath(path);
      const name = path === '/' ? '/' : path.split('/').filter(Boolean).pop() || path;
      workspaces.push({ id, name, path, default: path === root });
    }
    const defaultId = root ? await workspaceIdForPath(root) : '';
    return { response: directoryResult.response, data: { workspaces, defaultId, roots: root ? [root] : [] } };
  }

  async function handleConnector(pathname, url, method, body) {
    if (pathname === '/api/connectors') {
      if (method === 'GET') return jsonResponse(localConnector());
      return jsonResponse(localConnector());
    }
    if (pathname === `/api/connectors/${LOCAL_ID}/sessions`) {
      if (method === 'GET') return jsonResponse({ sessions: [] });
      if (method === 'POST') {
        const side = body?.kind === 'side' || !!body?.parentThreadId;
        const title = body?.title
          ? String(body.title).slice(0, 256)
          : (side ? '侧边对话' : undefined);
        let workspace = body?.workspace ? String(body.workspace) : '';
        if (!workspace && body?.workspaceId) workspace = await resolveWorkspace(body.workspaceId);
        const explicitMode = body?.mode ? String(body.mode) : undefined;
        const result = await nativeJson('/api/sessions', {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            ...(title ? { title } : {}),
            ...(workspace ? { workspace } : {}),
            ...(explicitMode ? { mode: explicitMode } : {}),
            ...(side ? { kind: 'side' } : {}),
          }),
        });
        if (!result.response.ok) return jsonResponse(result.data, result.response.status);
        const session = result.data;
        if (side) rememberSideSession(session.id, body?.parentThreadId || null);
        const workspaceId = await workspaceIdForPath(session.workspace_path);
        return jsonResponse({
          id: session.id,
          daemonSessionId: session.id,
          sessionId: session.id,
          workspaceId,
          workspace: session.workspace_path,
          agentMode: session.mode || explicitMode || 'code',
          mode: session.mode || explicitMode || 'code',
          title: session.title || '',
          ...(side && body?.parentThreadId ? { parentThreadId: body.parentThreadId } : {}),
          lastSequence: Number(session.last_sequence || 0),
        }, 201);
      }
      return errorResponse(405, 'method not allowed');
    }
    if (pathname === `/api/connectors/${LOCAL_ID}/sessions/bind`) {
      if (method !== 'POST') return errorResponse(405, 'method not allowed');
      const sessionId = body?.sessionId;
      if (!sessionId) return errorResponse(400, 'sessionId is required');
      const { response, thread } = await threadFromSession(String(sessionId));
      if (!response.ok) return jsonResponse(thread || { error: 'session not found' }, response.status);
      return jsonResponse(thread);
    }
    if (pathname === `/api/connectors/${LOCAL_ID}/workspaces`) {
      if (method === 'GET') {
        const result = await listWorkspaces();
        return jsonResponse(result.data, result.response.status);
      }
      if (method === 'POST') {
        const path = normalizeWorkspacePath(body?.path || '');
        if (!path) return errorResponse(400, 'path is required');
        const check = await nativeJson(`/api/directories?path=${encodeURIComponent(path)}`);
        if (!check.response.ok) return jsonResponse(check.data, check.response.status);
        const resolved = normalizeWorkspacePath(check.data.path || path);
        const id = await workspaceIdForPath(resolved);
        const entries = localWorkspaces().filter(item => item.path !== resolved && item.id !== id);
        entries.push({ id, name: resolved.split('/').filter(Boolean).pop() || resolved, path: resolved });
        saveLocalWorkspaces(entries);
        return jsonResponse({ id, name: resolved.split('/').filter(Boolean).pop() || resolved, path: resolved }, 201);
      }
      return errorResponse(405, 'method not allowed');
    }
    if (pathname === `/api/connectors/${LOCAL_ID}/workspaces/browse`) {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      const path = url.searchParams.get('path') || '';
      const result = await nativeJson(`/api/directories?path=${encodeURIComponent(path)}`);
      if (!result.response.ok) return jsonResponse(result.data, result.response.status);
      const data = result.data || {};
      return jsonResponse({
        path: data.path || path,
        parent: data.parent || null,
        roots: data.root ? [data.root] : [],
        entries: Array.isArray(data.directories) ? data.directories.map(item => ({ name: item.name, path: item.path })) : [],
      });
    }
    if (pathname === `/api/connectors/${LOCAL_ID}/daemon`) {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      const { response, data } = await nativeJson('/health');
      const health = response.ok ? data : {};
      return jsonResponse({
        version: health.version || null,
        pid: health.pid || null,
        uptimeMs: 0,
        binaryReplaced: false,
        sessions: { total: 0, running: 0 },
        connector: { connected: true, state: 'local', name: '本机电脑', lastError: null },
      });
    }
    return null;
  }

  async function handleCompatibility(pathname, url, method, body) {
    if (pathname === '/api/i18n/catalog') return jsonResponse({});
    if (pathname === '/api/user/balance') return jsonResponse({ balance: 0 });
    if (pathname === '/api/playground/thinking-capabilities') return jsonResponse({});
    if (pathname === '/api/providers' && method === 'GET') return null;
    if (pathname === '/api/user/models') {
      if (method !== 'GET') return errorResponse(405, 'method not allowed');
      const { response, data } = await nativeJson('/api/providers');
      if (!response.ok) return jsonResponse(data, response.status);
      const providers = Array.isArray(data?.providers) ? data.providers : [];
      const models = [];
      const opaqueModelId = (value) => {
        const id = String(value || '').trim();
        return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id)
          || /^model_\d{10,}/i.test(id);
      };
      const pushModel = (providerId, providerName, model, hasApiKey = true) => {
        const modelId = String(model?.id || model?.model_id || '');
        if (!providerId || !modelId) return;
        const rawName = [model?.name, model?.alias, model?.upstream_model_id]
          .find(value => value && String(value).trim() && String(value).trim() !== modelId && !opaqueModelId(value)) || '';
        const name = rawName
          || (providerId === 'crewrouter' && opaqueModelId(modelId)
            ? `${modelId.slice(0, 8)}…`
            : modelId);
        models.push({
          id: combinedModelId(providerId, modelId),
          name,
          provider: providerName,
          provider_id: providerId,
          model_id: modelId,
          upstream_model_id: model?.upstream_model_id || '',
          alias: model?.alias || '',
          team_name: model?.team_name || '',
          series: model?.series || '',
          series_icon_url: model?.series_icon_url || '',
          context: model?.context,
          has_api_key: hasApiKey,
        });
      };
      for (const provider of providers) {
        const providerId = String(provider.id || '');
        const providerName = provider.name || providerId;
        const list = Array.isArray(provider.models) ? provider.models : [];
        const hasApiKey = provider.has_api_key !== false;
        for (const model of list) pushModel(providerId, providerName, model, hasApiKey);
      }
      // CrewRouter models live in the CrewRouter connection rather than the
      // saved-provider catalog. Always merge the native CrewRouter listing so
      // its human-readable names win over proxy-injected catalog rows.
      try {
        const crewConnection = await nativeJson('/api/crewrouter/connection');
        if (crewConnection.response.ok && crewConnection.data?.connected === true) {
          const pushCrewModel = model => pushModel('crewrouter', 'CrewRouter', model, true);
          let page = 1;
          let more = true;
          while (more && page <= 100) {
            const crew = await nativeJson(`/api/crewrouter/models?page=${page}`);
            if (!crew.response.ok) break;
            const rows = Array.isArray(crew.data?.models) ? crew.data.models : [];
            if (!rows.length) break;
            for (const model of rows) pushCrewModel(model);
            more = crew.data?.has_more === true;
            page += 1;
          }
        }
      } catch (_) {}
      const byId = new Map();
      for (const model of models) {
        if (model.id) byId.set(model.id, model);
      }
      return jsonResponse([...byId.values()]);
    }
    if (pathname === '/api/connectors/local/daemon') return jsonResponse({ connected: true, state: 'local', name: '本机电脑' });
    if (pathname === '/api/playground/chat' || pathname === '/api/agent/manage/attachments' || pathname === '/api/agent/manage/attachments/url' || pathname === '/api/agent/error-reports') {
      return errorResponse(501, '该接口在本机模式下不可用');
    }
    return null;
  }

  const MARKDOWN_ALLOWED_TAGS = new Set(['P', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'UL', 'OL', 'LI', 'CODE', 'PRE', 'BLOCKQUOTE', 'STRONG', 'EM', 'DEL', 'S', 'A', 'TABLE', 'THEAD', 'TBODY', 'TFOOT', 'TR', 'TH', 'TD', 'BR', 'HR', 'SPAN']);
  const MARKDOWN_DANGEROUS_TAGS = new Set(['SCRIPT', 'IFRAME', 'OBJECT', 'EMBED', 'FORM', 'INPUT', 'BUTTON', 'TEXTAREA', 'SELECT', 'STYLE', 'LINK', 'META', 'BASE', 'SVG', 'MATH', 'VIDEO', 'AUDIO', 'SOURCE', 'CANVAS']);
  const MARKDOWN_ALLOWED_ATTRS = new Set(['href', 'title', 'target', 'rel']);
  const escapeMarkdownHtml = value => String(value ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');

  function safeMarkdown(text) {
    const input = String(text ?? '');
    let raw = '';
    try {
      if (window.marked?.parse) raw = window.marked.parse(input, { mangle: false, headerIds: false });
    } catch (_) {}
    if (!raw) return escapeMarkdownHtml(input).replace(/\n/g, '<br>');
    if (typeof document === 'undefined' || !document.createElement) {
      return escapeMarkdownHtml(input).replace(/\n/g, '<br>');
    }
    const template = document.createElement('template');
    template.innerHTML = raw;
    const walk = node => {
      for (const child of Array.from(node.children)) {
        if (MARKDOWN_DANGEROUS_TAGS.has(child.tagName) || !MARKDOWN_ALLOWED_TAGS.has(child.tagName)) {
          child.remove();
          continue;
        }
        for (const attr of Array.from(child.attributes)) {
          const name = attr.name.toLowerCase();
          if (!MARKDOWN_ALLOWED_ATTRS.has(name) || name.startsWith('on')) child.removeAttribute(attr.name);
        }
        if (child.tagName === 'A') {
          const href = String(child.getAttribute('href') || '').trim();
          if (!/^(https?:\/\/|\/(?!\/)|#|\.\.?\/)/i.test(href)) child.removeAttribute('href');
          child.setAttribute('target', '_blank');
          child.setAttribute('rel', 'noopener noreferrer');
        }
        walk(child);
      }
    };
    walk(template.content);
    return template.innerHTML;
  }

  const decodeBody = async (input, init) => {
    if (!init?.body || typeof init.body !== 'string') return init?.body ?? null;
    try { return JSON.parse(init.body); } catch (_) { return init.body; }
  };

  async function adaptedFetch(input, init = {}) {
    const rawUrl = typeof input === 'string' ? input : input?.url || '';
    const url = new URL(rawUrl, window.location.origin);
    const pathname = url.pathname;
    const method = String(init.method || input?.method || 'GET').toUpperCase();
    if (!pathname.startsWith('/api/')) return nativeFetch(input, init);
    if (pathname === '/api/sessions/events' || pathname.endsWith('/events')) {
      if (pathname.startsWith('/api/connectors/threads/')) {
        return handleThreads(pathname, url, method, await decodeBody(input, init), init.signal);
      }
      return nativeFetch(input, init);
    }
    if (pathname === '/api/connectors' || pathname.startsWith('/api/connectors/')) {
      const connectorResult = await handleConnector(pathname, url, method, await decodeBody(input, init));
      if (connectorResult) return connectorResult;
      const threadResult = await handleThreads(pathname, url, method, await decodeBody(input, init), init.signal);
      if (threadResult) return threadResult;
      return errorResponse(404, '未找到本地连接器接口');
    }
    const compat = await handleCompatibility(pathname, url, method, await decodeBody(input, init));
    if (compat) return compat;
    return nativeFetch(input, init);
  }

  function showToast(message, type = 'info') {
    const stack = document.getElementById('toast-stack');
    if (!stack) return;
    const node = document.createElement('div');
    node.className = `app-toast app-toast--${type}`;
    node.textContent = String(message || '');
    stack.appendChild(node);
    setTimeout(() => node.remove(), 3200);
  }

  window.fetch = adaptedFetch;

  window.app = {
    user: { isAdmin: false },
    ...(window.app || {}),
    _csrfHeaders(extra = {}) { return Promise.resolve(extra || {}); },
    _renderSafeMarkdown: safeMarkdown,
    showToast,
    navigateTo(page) { if (page === 'bloraAgent') window.BloraAgentPage?.open('chat'); },
    _writeConsoleHash() {},
    openSuiteDetail() {},
  };
  if (!window.app.user) window.app.user = { isAdmin: false };

  window.BloraStepUp = {
    formatRemaining(ms) { return `${Math.max(0, Math.ceil(Number(ms || 0) / 1000))}s`; },
    isStepUpRequired() { return false; },
    getMethods() { return Promise.resolve([]); },
    ensureSudo() { return Promise.resolve(false); },
  };

  loadRuns();
  localWorkspaces();

  window.__bloraLocalAdapter = {
    workspaceIdForPath,
    combinedModelId,
    splitModelId,
    canonicalPermission,
    normalizeServerEvent,
    transcriptMessages,
    safeMarkdown,
    completeAckReceipt,
  };
}());
