export type LocalDaemonOptions = { mode: "local" } & (
  | { home: string; endpoint?: never; token?: never }
  | { endpoint: string; token: string; home?: never }
);

export interface RemoteGatewayOptions {
  mode: "remote";
  /** HTTPS origin of a dedicated SDK gateway. */
  endpoint: string;
  getToken(): string | Promise<string>;
}

export interface DaemonSessionSummary {
  id: string;
  title: string | null;
  workspace_path: string;
  mode: string;
  status: string;
  last_sequence: number;
  run_status?: string | null;
}

export interface DaemonSessionSnapshot extends DaemonSessionSummary {
  transcript: unknown[];
}

export interface DaemonEvent {
  sequence: number;
  type: string;
  payload: unknown;
  /** Present on SSE frames, not necessarily on history frames. */
  status?: string | null;
}

export interface DaemonRunStatus {
  session_id: string;
  request_id: string;
  run_id: string | null;
  status: "running" | "succeeded" | "failed" | "cancelled" | "interrupted";
  recovery_guidance?: unknown;
}

export interface DaemonRun {
  readonly requestId: string;
  status(): Promise<DaemonRunStatus>;
  wait(options?: { timeoutMs?: number }): Promise<DaemonRunStatus>;
}

export interface DaemonSession {
  readonly id: string;
  snapshot(): Promise<DaemonSessionSnapshot>;
  run(prompt: string, options?: { requestId?: string; mock?: boolean }): Promise<DaemonRun>;
  runByRequestId(requestId: string): DaemonRun;
  /** Cancels the session's current run, not a specific historical run. */
  cancelActiveRun(): Promise<{ cancelled: string }>;
  /** Session-wide stream. Resume after the last sequence you processed. */
  events(options?: { after?: number }): AsyncIterableIterator<DaemonEvent>;
}

export class DaemonError extends Error {
  readonly status?: number;
}

export class DaemonAgent {
  private constructor();
  static connect(options: LocalDaemonOptions | RemoteGatewayOptions): Promise<DaemonAgent>;
  readonly capabilities: readonly string[];
  listSessions(): Promise<DaemonSessionSummary[]>;
  createSession(options?: { title?: string; workspace?: string; mode?: string }): Promise<DaemonSession>;
  openSession(id: string): Promise<DaemonSession>;
  /** Disconnects this client; does not stop the daemon or cancel runs. */
  close(): void;
}
