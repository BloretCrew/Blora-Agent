// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

import { chmod, lstat, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

export function redactToken(token) {
  if (typeof token !== "string" || token.length === 0) return "<none>";
  const visible = Math.min(6, Math.max(2, Math.floor(token.length / 4)));
  return `${token.slice(0, visible)}***`;
}

export function resolveConfigPath(env = process.env) {
  if (env.BLORA_CONNECTOR_CONFIG) {
    return env.BLORA_CONNECTOR_CONFIG;
  }
  const home = env.HOME || env.USERPROFILE || homedir();
  return join(home, ".config", "blora", "connector.json");
}

export function resolveDaemonHome(env = process.env, config = null) {
  if (env.BLORA_HOME) return env.BLORA_HOME;
  if (config?.daemon?.home) return config.daemon.home;
  const home = env.HOME || env.USERPROFILE || homedir();
  return join(home, ".blora");
}

export function validateServerUrl(raw) {
  let url;
  try {
    url = new URL(raw);
  } catch {
    throw new Error("Invalid server URL");
  }
  if (url.username || url.password || url.search || url.hash) {
    throw new Error("Server URL must not contain credentials, query, or fragment");
  }
  const isLoopbackHttp = url.protocol === "http:"
    && (url.hostname === "127.0.0.1" || url.hostname === "::1" || url.hostname === "[::1]");
  if (url.protocol !== "https:" && !isLoopbackHttp) {
    throw new Error("Server URL must use https:// (http:// is only allowed on loopback)");
  }
  return url.origin;
}

export function deriveWsUrl(serverOrigin, explicitWsUrl) {
  if (explicitWsUrl) {
    const url = new URL(explicitWsUrl);
    if (url.search || url.hash || url.username || url.password) {
      throw new Error("WebSocket URL must not contain credentials, query, or fragment");
    }
    const isLoopbackWs = url.protocol === "ws:"
      && (url.hostname === "127.0.0.1" || url.hostname === "::1" || url.hostname === "[::1]");
    if (url.protocol !== "wss:" && !isLoopbackWs) {
      throw new Error("WebSocket URL must use wss:// (ws:// is only allowed on loopback)");
    }
    return url.toString();
  }
  const base = new URL(serverOrigin);
  base.protocol = base.protocol === "http:" ? "ws:" : "wss:";
  base.pathname = "/api/connectors/ws";
  return base.toString();
}

export async function writeConfig(configPath, data) {
  const dir = dirname(configPath);
  await mkdir(dir, { recursive: true, mode: 0o700 });
  if (process.platform !== "win32") {
    await chmod(dir, 0o700).catch(() => {});
  }
  const payload = JSON.stringify(data, null, 2) + "\n";
  await writeFile(configPath, payload, { encoding: "utf8", mode: 0o600 });
  if (process.platform !== "win32") {
    await chmod(configPath, 0o600);
  }
}

export async function readConfig(configPath, env = process.env) {
  let raw = null;
  let exists = false;
  try {
    const stat = await lstat(configPath);
    if (!stat.isFile()) {
      throw new Error(`Connector config is not a regular file: ${configPath}`);
    }
    if (process.platform !== "win32" && typeof process.getuid === "function") {
      if (stat.uid !== process.getuid()) {
        throw new Error(`Connector config must be owned by current user: ${configPath}`);
      }
      if ((stat.mode & 0o077) !== 0) {
        throw new Error(`Connector config permissions are too open (expected 0600): ${configPath}`);
      }
    }
    raw = JSON.parse(await readFile(configPath, "utf8"));
    exists = true;
  } catch (error) {
    if (error?.code !== "ENOENT") throw error;
  }

  const merged = {
    ...(raw && typeof raw === "object" ? raw : {}),
  };
  if (env.BLORA_CONNECTOR_SERVER) merged.server = validateServerUrl(env.BLORA_CONNECTOR_SERVER);
  if (env.BLORA_CONNECTOR_WS_URL) merged.wsUrl = deriveWsUrl(merged.server || "https://localhost", env.BLORA_CONNECTOR_WS_URL);
  if (env.BLORA_CONNECTOR_TOKEN) merged.token = env.BLORA_CONNECTOR_TOKEN;
  if (env.BLORA_CONNECTOR_ID) merged.connectorId = env.BLORA_CONNECTOR_ID;
  if (env.BLORA_CONNECTOR_NAME) merged.name = env.BLORA_CONNECTOR_NAME;

  if (env.BLORA_DAEMON_ENDPOINT && env.BLORA_DAEMON_TOKEN) {
    merged.daemon = {
      ...(merged.daemon || {}),
      endpoint: env.BLORA_DAEMON_ENDPOINT,
      token: env.BLORA_DAEMON_TOKEN,
    };
  }

  return { exists, config: merged };
}

export async function removeConfig(configPath) {
  try {
    await rm(configPath, { force: true });
    return true;
  } catch {
    return false;
  }
}
