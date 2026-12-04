// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

// Reference adapter that exposes a connected DaemonAgent as the structural
// Agent interface accepted by createApplicationBackend({ createAgent }).

import { randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { DaemonAgent, DaemonError } from "./local.js";

const TERMINAL = new Set(["succeeded", "failed", "cancelled", "interrupted"]);
const MAX_LIMIT = 2000;

function adapterFailure(message, kind, cause) {
  const error = new Error(message, { cause });
  error.name = "DaemonApplicationAgentError";
  error.kind = kind;
  return error;
}

// The application protocol expects the stdio transcript shape, not the
// daemon's display-oriented TranscriptJson items.
function transcriptView(items) {
  const out = [];
  for (const item of Array.isArray(items) ? items : []) {
    if (item?.kind === "user") out.push({ User: { text: String(item.text ?? "") } });
    else if (item?.kind === "assistant") out.push({ Assistant: { text: String(item.text ?? "") } });
  }
  return out;
}

export class DaemonApplicationAgent {
  #daemon;
  #pollMs;
  #runTimeoutMs;
  #closed = false;

  /**
   * @param daemon Connected DaemonAgent. Build one per principal; identity
   *   must come from the host, never from a request body.
   * @param callbacks Accepted for createApplicationBackend({ createAgent })
   *   compatibility. Daemon approvals and questions stay on the daemon's
   *   native API: approval records do not carry a run ID, so they are not
   *   translated into onApproval/onQuestion here.
   */
  constructor(daemon, callbacks = {}, options = {}) {
    if (!daemon || typeof daemon.listSessions !== "function"
      || typeof daemon.openSession !== "function" || typeof daemon.close !== "function") {
      throw new TypeError("expected a connected DaemonAgent");
    }
    this.#daemon = daemon;
    this.callbacks = callbacks;
    this.#pollMs = options.pollMs ?? 250;
    this.#runTimeoutMs = options.runTimeoutMs ?? 86_400_000;
  }

  static async connect(options, callbacks, adapterOptions) {
    return new DaemonApplicationAgent(await DaemonAgent.connect(options), callbacks, adapterOptions);
  }

  get capabilities() { return this.#daemon.capabilities; }

  async listSessions() {
    return (await this.#daemon.listSessions())
      .map(({ id, title }) => ({ sessionId: id, title: title ?? null }));
  }

  async createSession(options = {}) {
    return this.#session(await this.#daemon.createSession({ title: options.title }));
  }

  async openSession(id) {
    try {
      return this.#session(await this.#daemon.openSession(id));
    } catch (error) {
      if (error instanceof DaemonError && error.status === 404) {
        error.data = { kind: "session_not_found" };
      }
      throw error;
    }
  }

  async close() {
    if (this.#closed) return;
    this.#closed = true;
    this.#daemon.close();
  }

  #session(session) {
    /* eslint-disable-next-line @typescript-eslint/no-this-alias */
    const agent = this;
    return Object.freeze({
      id: session.id,
      async project() {
        const snapshot = await session.snapshot();
        return {
          last_sequence: Number.isSafeInteger(snapshot?.last_sequence) ? snapshot.last_sequence : 0,
          transcript: transcriptView(snapshot?.transcript),
        };
      },
      events: (afterSequence, { limit = 100 } = {}) => agent.#historyPage(session, afterSequence, limit),
      async run(prompt) {
        const requestId = randomUUID();
        const run = await session.run(prompt, { requestId });
        return agent.#run(session, run, requestId);
      },
    });
  }

  async #historyPage(session, afterSequence, limit) {
    if (!Number.isSafeInteger(afterSequence) || afterSequence < 0) {
      throw adapterFailure("event cursor must be a non-negative integer", "invalid_cursor");
    }
    if (!Number.isSafeInteger(limit) || limit < 1 || limit > MAX_LIMIT) {
      throw adapterFailure("event limit must be between 1 and 2000", "invalid_limit");
    }
    const page = await session.history({ after: afterSequence, limit });
    if (!Array.isArray(page?.events)) {
      throw adapterFailure("invalid daemon event history page", "invalid_history_page");
    }
    let expected = afterSequence;
    for (const event of page.events) {
      if (event?.sequence !== expected + 1) {
        throw adapterFailure("daemon event history is not contiguous", "non_contiguous_events");
      }
      expected = event.sequence;
    }
    return page.events;
  }

  #run(session, run, requestId) {
    /* eslint-disable-next-line @typescript-eslint/no-this-alias */
    const agent = this;
    return Object.freeze({
      id: requestId,
      async *events() {
        let cursor = 0;
        let runId = null;
        for (;;) {
          const status = await run.status();
          runId ??= status.run_id ?? null;
          for (const event of await agent.#historyPage(session, cursor, 100)) {
            cursor = event.sequence;
            if (runId !== null && event.run_id === runId) yield event;
          }
          // Emitting nothing for an unbound RunId is deliberate: a canonical
          // run ID is only trustworthy once the daemon has persisted it.
          if (TERMINAL.has(status.status)) return;
          await delay(agent.#pollMs);
        }
      },
      async wait() {
        let status;
        try {
          status = await run.wait({ timeoutMs: agent.#runTimeoutMs });
        } catch (error) {
          throw adapterFailure("daemon run outcome is unknown", "interrupted", error);
        }
        if (status.status === "interrupted") {
          throw adapterFailure("daemon run outcome is unknown (interrupted)", "interrupted");
        }
        return {
          runId: status.run_id ?? requestId,
          status: status.status === "succeeded" ? "completed" : status.status,
          finalText: "",
          lastSequence: await agent.#lastSequence(session),
          usage: { inputTokens: 0, outputTokens: 0, cachedTokens: 0 },
        };
      },
      async cancel() {
        return run.cancel();
      },
    });
  }

  async #lastSequence(session) {
    try {
      const snapshot = await session.snapshot();
      return Number.isSafeInteger(snapshot?.last_sequence) ? snapshot.last_sequence : 0;
    } catch {
      return 0;
    }
  }
}

export function createDaemonApplicationAgent(daemon, callbacks, options) {
  return new DaemonApplicationAgent(daemon, callbacks, options);
}

export async function connectDaemonApplicationAgent(options, callbacks, adapterOptions) {
  return DaemonApplicationAgent.connect(options, callbacks, adapterOptions);
}