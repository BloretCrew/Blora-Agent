// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

import { readFileSync } from "node:fs";
import { hostname } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { DaemonAgent } from "@bloret-crew/blora-agent-sdk";
import { createConnectorHost } from "@bloret-crew/blora-agent-sdk/connector-host";
import {
  deriveWsUrl,
  readConfig,
  redactToken,
  removeConfig,
  resolveConfigPath,
  resolveDaemonHome,
  validateServerUrl,
  writeConfig,
} from "./config.js";
import { connectWebSocket, WebSocketConnectError } from "./ws-client.js";

const PKG_VERSION = JSON.parse(
  readFileSync(new URL("../package.json", import.meta.url), "utf8"),
).version;

export function computeBackoffMs(attempt, { baseMs = 1000, maxMs = 30_000, random = Math.random } = {}) {
  const exp = Math.min(maxMs, baseMs * (2 ** Math.min(attempt, 10)));
  const jitter = 0.5 + random() * 0.5;
  return Math.round(exp * jitter);
}

function parseFlags(args) {
  const flags = {};
  const positionals = [];
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--help" || arg === "-h") {
      flags.help = true;
    } else if (arg === "--version" || arg === "-v") {
      flags.version = true;
    } else if (arg.startsWith("--")) {
      const eq = arg.indexOf("=");
      if (eq !== -1) {
        flags[arg.slice(2, eq)] = arg.slice(eq + 1);
      } else {
        const key = arg.slice(2);
        const next = args[i + 1];
        if (next !== undefined && !next.startsWith("-")) {
          flags[key] = next;
          i++;
        } else {
          flags[key] = true;
        }
      }
    } else {
      positionals.push(arg);
    }
  }
  return { flags, positionals };
}

function daemonConnectOptions(config, env) {
  const endpoint = env.BLORA_DAEMON_ENDPOINT || config?.daemon?.endpoint;
  const token = env.BLORA_DAEMON_TOKEN || config?.daemon?.token;
  if (endpoint && token) {
    return { mode: "local", endpoint, token };
  }
  return { mode: "local", home: resolveDaemonHome(env, config) };
}

function formatDaemonUnavailableHint(error) {
  const msg = error?.message || String(error);
  return [
    `无法连接到本机 Blora Daemon (${msg})。`,
    "请先在本地启动 Daemon：",
    "  blora daemon start --background",
    "（连接器不会自动拉起 Daemon；Windows 无 discovery 时请通过环境变量 BLORA_DAEMON_ENDPOINT / BLORA_DAEMON_TOKEN 或配置文件 daemon.{endpoint,token} 指定。）",
  ].join("\n");
}

function helpText() {
  return [
    `blora-connector v${PKG_VERSION}`,
    "",
    "用法:",
    "  blora-connector pair --server <https://...> --code <code> [--name <name>]",
    "  blora-connector start",
    "  blora-connector status",
    "  blora-connector doctor",
    "  blora-connector logout",
    "",
    "环境变量:",
    "  BLORA_CONNECTOR_CONFIG   覆盖配置文件路径 (默认 ~/.config/blora/connector.json)",
    "  BLORA_CONNECTOR_TOKEN    覆盖连接器 Bearer token",
    "  BLORA_CONNECTOR_WS_URL   覆盖 CrewRouter WebSocket 地址",
    "  BLORA_HOME               覆盖本机 Daemon home 目录",
    "  BLORA_DAEMON_ENDPOINT    显式指定本机 Daemon loopback 地址 (Windows/无 discovery)",
    "  BLORA_DAEMON_TOKEN       显式指定本机 Daemon 控制 token",
  ].join("\n");
}

export async function runCli(argv, deps = {}) {
  const env = deps.env ?? process.env;
  const out = line => (deps.stdout ?? process.stdout).write(`${line}\n`);
  const err = line => (deps.stderr ?? process.stderr).write(`${line}\n`);
  const fetchImpl = deps.fetchImpl ?? globalThis.fetch;
  const connectDaemon = deps.connectDaemon ?? (opts => DaemonAgent.connect(opts));
  const connectWs = deps.connectWs ?? ((url, opts) => connectWebSocket(url, opts));
  const sleep = deps.sleep ?? ((ms, signal) => delay(ms, undefined, { signal }));
  const signalSource = deps.signalSource ?? process;

  const { flags, positionals } = parseFlags(argv);
  const command = positionals[0];

  if (flags.version && !command) {
    out(PKG_VERSION);
    return 0;
  }
  if (!command || flags.help) {
    out(helpText());
    return 0;
  }

  const configPath = resolveConfigPath(env);

  if (command === "pair") {
    const serverRaw = flags.server;
    const code = flags.code;
    const name = typeof flags.name === "string" && flags.name.trim()
      ? flags.name.trim()
      : hostname();

    if (typeof serverRaw !== "string" || !serverRaw) {
      err("缺少必填参数 --server <https://...>");
      return 2;
    }
    if (typeof code !== "string" || !code.trim()) {
      err("缺少必填参数 --code <code>");
      return 2;
    }

    let serverOrigin;
    try {
      serverOrigin = validateServerUrl(serverRaw);
    } catch (error) {
      err(`服务器地址无效: ${error.message}`);
      return 2;
    }

    const pairUrl = new URL("/api/connectors/pair", serverOrigin).toString();
    let response;
    try {
      response = await fetchImpl(pairUrl, {
        method: "POST",
        headers: { "content-type": "application/json", accept: "application/json" },
        body: JSON.stringify({
          code: code.trim(),
          name,
          platform: process.platform,
          version: PKG_VERSION,
        }),
      });
    } catch (error) {
      err(`配对请求失败: ${error?.message || String(error)}`);
      return 1;
    }

    if (!response.ok) {
      let detail = "";
      try { detail = await response.text(); } catch {}
      err(`配对失败 (HTTP ${response.status})${detail ? `: ${detail.slice(0, 200)}` : ""}`);
      return 1;
    }

    const body = await response.json();
    if (!body || typeof body.connectorId !== "string" || typeof body.token !== "string" || !body.token) {
      err("配对响应缺少 connectorId 或 token");
      return 1;
    }

    const wsUrl = deriveWsUrl(serverOrigin, body.wsUrl);
    await writeConfig(configPath, {
      server: serverOrigin,
      wsUrl,
      connectorId: body.connectorId,
      name,
      token: body.token,
      pairedAt: new Date().toISOString(),
    });

    out(`配对成功: connectorId=${body.connectorId}, name=${name}, token=${redactToken(body.token)}`);
    out(`配置已保存至 ${configPath} (权限 0600)`);
    out("注意：连接启动后，您的会话内容将发送到 CrewRouter 服务端进行中继；您可随时在 CrewRouter 网页端撤销此连接器，或运行 blora-connector logout。");
    return 0;
  }

  if (command === "logout") {
    await removeConfig(configPath);
    out(`已清除本机连接器配置 (${configPath})。如需彻底失效，请在 CrewRouter 网页端撤销该连接器 token。`);
    return 0;
  }

  if (command === "status") {
    let loaded;
    try {
      loaded = await readConfig(configPath, env);
    } catch (error) {
      err(`读取配置失败: ${error.message}`);
      return 1;
    }
    const { exists, config } = loaded;
    out(`配置文件: ${configPath} (${exists ? "已配对" : "未配对"})`);
    if (config.connectorId || config.token) {
      out(`连接器 ID: ${config.connectorId ?? "<unset>"}`);
      out(`连接器名称: ${config.name ?? "<unset>"}`);
      out(`服务端地址: ${config.server ?? config.wsUrl ?? "<unset>"}`);
      out(`Token 前缀: ${redactToken(config.token)}`);
    }

    const daemonOpts = daemonConnectOptions(config, env);
    let daemon = null;
    try {
      daemon = await connectDaemon(daemonOpts);
      const sessions = await daemon.listSessions();
      out(`本机 Daemon: 已连接 (sessions=${sessions.length}, capabilities=${daemon.capabilities.join(",")})`);
      return 0;
    } catch (error) {
      out(`本机 Daemon: 未连接 (${error?.message || String(error)})`);
      return exists ? 0 : 1;
    } finally {
      daemon?.close();
    }
  }

  if (command === "doctor") {
    let ok = true;
    const nodeMajor = Number.parseInt(process.versions.node.split(".")[0], 10);
    const nodeMinor = Number.parseInt(process.versions.node.split(".")[1], 10);
    const nodeOk = nodeMajor > 18 || (nodeMajor === 18 && nodeMinor >= 17);
    out(`[${nodeOk ? "PASS" : "FAIL"}] Node.js 版本: ${process.versions.node} (要求 >=18.17)`);
    if (!nodeOk) ok = false;

    let loaded = { exists: false, config: {} };
    try {
      loaded = await readConfig(configPath, env);
      out(`[${loaded.exists ? "PASS" : "WARN"}] 配置文件: ${configPath} (${loaded.exists ? "权限与格式正常" : "未找到，请先运行 pair"})`);
      if (!loaded.exists && !loaded.config.token) ok = false;
    } catch (error) {
      out(`[FAIL] 配置文件检查失败: ${error.message}`);
      ok = false;
    }

    const cfg = loaded.config;
    if (cfg.token) {
      out(`[PASS] Connector Token: ${redactToken(cfg.token)}`);
    } else {
      out("[FAIL] 缺少 Connector Token");
      ok = false;
    }

    try {
      const wsUrl = deriveWsUrl(cfg.server || "https://localhost", cfg.wsUrl);
      out(`[PASS] WebSocket 端点: ${wsUrl}`);
    } catch (error) {
      out(`[FAIL] WebSocket 端点无效: ${error.message}`);
      ok = false;
    }

    const daemonOpts = daemonConnectOptions(cfg, env);
    let daemon = null;
    try {
      daemon = await connectDaemon(daemonOpts);
      const caps = daemon.capabilities ?? [];
      out(`[PASS] 本机 Daemon 可达 (capabilities=${caps.join(",")})`);
      if (!caps.includes("runs.cancel_by_request")) {
        out("[WARN] Daemon 未声明 runs.cancel_by_request，按 request_id 取消不可用");
      }
    } catch (error) {
      out(`[FAIL] 本机 Daemon 不可达: ${error?.message || String(error)}`);
      out("       请运行: blora daemon start --background");
      ok = false;
    } finally {
      daemon?.close();
    }

    return ok ? 0 : 1;
  }

  if (command === "start") {
    let loaded;
    try {
      loaded = await readConfig(configPath, env);
    } catch (error) {
      err(`读取配置失败: ${error.message}`);
      return 1;
    }
    const cfg = loaded.config;
    if (!cfg.token || (!cfg.wsUrl && !cfg.server) || !cfg.connectorId) {
      err("连接器尚未配对或配置不完整，请先运行: blora-connector pair --server <https://...> --code <code>");
      return 1;
    }

    let wsUrl;
    try {
      wsUrl = deriveWsUrl(cfg.server || "https://localhost", cfg.wsUrl);
    } catch (error) {
      err(`WebSocket 地址无效: ${error.message}`);
      return 1;
    }

    const daemonOpts = daemonConnectOptions(cfg, env);
    let daemon;
    try {
      daemon = await connectDaemon(daemonOpts);
    } catch (error) {
      err(formatDaemonUnavailableHint(error));
      return 1;
    }

    const stopController = new AbortController();
    let activeHost = null;

    const onSignal = () => {
      if (stopController.signal.aborted) return;
      stopController.abort();
      out("正在优雅关闭连接器（拒绝未决审批并断开连接）...");
    };
    signalSource.on("SIGINT", onSignal);
    signalSource.on("SIGTERM", onSignal);

    let exitCode = 0;
    let attempt = 0;

    try {
      out(`已附着本机 Daemon，正在连接 CrewRouter (${wsUrl}, connectorId=${cfg.connectorId}, token=${redactToken(cfg.token)})...`);
      while (!stopController.signal.aborted) {
        let transport;
        try {
          transport = await connectWs(wsUrl, { token: cfg.token });
        } catch (error) {
          if (error instanceof WebSocketConnectError && (error.statusCode === 401 || error.statusCode === 403)) {
            err(`连接器认证被拒绝 (HTTP ${error.statusCode})，token 可能已撤销，请重新配对。`);
            exitCode = 1;
            break;
          }
          const waitMs = computeBackoffMs(attempt++);
          err(`连接 CrewRouter 失败 (${error?.message || String(error)})，${waitMs}ms 后重试...`);
          try {
            await sleep(waitMs, stopController.signal);
          } catch {
            break;
          }
          continue;
        }

        attempt = 0;
        const host = createConnectorHost({
          daemon,
          transport,
          connector: {
            id: cfg.connectorId,
            name: cfg.name || hostname(),
            version: PKG_VERSION,
          },
        });
        activeHost = host;

        const closedPromise = new Promise(resolve => {
          transport.onClose(reason => resolve(reason));
          stopController.signal.addEventListener("abort", () => resolve({ aborted: true }), { once: true });
        });

        await host.start();
        out("已连接到 CrewRouter 中继服务。");

        const reason = await closedPromise;
        await host.close().catch(() => {});
        activeHost = null;

        if (stopController.signal.aborted) break;

        if (reason?.code === 1008) {
          err("CrewRouter 策略拒绝连接 (1008)，token 可能已撤销，停止重连。");
          exitCode = 1;
          break;
        }

        const waitMs = computeBackoffMs(attempt++);
        err(`与 CrewRouter 连接断开，${waitMs}ms 后重连...`);
        try {
          await sleep(waitMs, stopController.signal);
        } catch {
          break;
        }
      }
    } finally {
      signalSource.off?.("SIGINT", onSignal);
      signalSource.off?.("SIGTERM", onSignal);
      if (activeHost) {
        await activeHost.close().catch(() => {});
      }
      daemon.close();
    }

    return exitCode;
  }

  err(`未知命令: ${command}`);
  out(helpText());
  return 2;
}
