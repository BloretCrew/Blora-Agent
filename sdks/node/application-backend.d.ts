import type { IncomingMessage, ServerResponse } from "node:http";
import type { AgentOptions } from "./index.js";

export interface ApplicationBackendOptions {
  origin: string;
  dataDirectory: string;
  prefix?: string;
  decisionTimeoutMs?: number;
  authenticate(request: IncomingMessage): string | null | Promise<string | null>;
  agentOptions(principal: string): AgentOptions | Promise<AgentOptions>;
  authorizeApproval?(principal: string, request: Record<string, unknown>): boolean | Promise<boolean>;
}

export function createApplicationBackend(options: ApplicationBackendOptions): {
  handle(request: IncomingMessage, response: ServerResponse): Promise<void>;
  close(): Promise<void>;
};
