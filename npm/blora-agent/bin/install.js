#!/usr/bin/env node

const { chmodSync, copyFileSync, createWriteStream, existsSync, mkdirSync, rmSync, unlinkSync } = require("node:fs");
const { tmpdir } = require("node:os");
const path = require("node:path");
const { execFile } = require("node:child_process");
const { promisify } = require("node:util");
const { pipeline } = require("node:stream/promises");
const { request: httpsRequest } = require("node:https");
const { request: httpRequest } = require("node:http");

const execFileAsync = promisify(execFile);

const version = require("../package.json").version;
const repo = "BloretCrew/Blora-Agent";
const installDir = path.join(__dirname);
const executable = process.platform === "win32" ? "blora.exe" : "blora";
const destination = path.join(installDir, executable);
const DOWNLOAD_TIMEOUT_MS = 120_000;
const POWERSHELL_TIMEOUT_MS = 300_000;
const MAX_ATTEMPTS = 6;
const PROXY_ENV_VARS = [
  "HTTPS_PROXY",
  "https_proxy",
  "ALL_PROXY",
  "all_proxy",
  "HTTP_PROXY",
  "http_proxy",
];

function platformAsset(platform = process.platform, architecture = process.arch) {
  const arch = architecture === "x64" ? "x86_64" : architecture === "arm64" ? "aarch64" : architecture;
  const platformName = {
    linux: "linux",
    darwin: "macos",
    win32: "windows",
  }[platform];
  if (!platformName) throw new Error(`unsupported platform: ${platform}`);
  const ext = platformName === "windows" ? "zip" : "tar.gz";
  return `blora-${version}-${platformName}-${arch}.${ext}`;
}

function wait(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function releaseDownloadUrl(asset) {
  const override = process.env.BLORA_DOWNLOAD_URL?.trim();
  if (override) return override;
  const base = (process.env.BLORA_DOWNLOAD_BASE_URL?.trim() || `https://github.com/${repo}/releases/download`).replace(/\/+$/, "");
  return `${base}/v${version}/${asset}`;
}

function hasProxyEnvironment(env = process.env) {
  return PROXY_ENV_VARS.some((name) => Boolean(env[name]?.trim()));
}

function proxyUrl(env = process.env) {
  for (const name of PROXY_ENV_VARS) {
    const value = env[name]?.trim();
    if (value) return value;
  }
  return "";
}

function powershellQuote(value) {
  return `'${String(value).replaceAll("'", "''")}'`;
}

function powershellDownloadArgs(url, destinationPath, proxy = "") {
  const proxySetup = proxy && /^https?:\/\//i.test(proxy)
    ? `$client.Proxy = New-Object System.Net.WebProxy(${powershellQuote(proxy)})`
    : "";
  const script = [
    "$ErrorActionPreference = 'Stop'",
    "$ProgressPreference = 'SilentlyContinue'",
    "[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12",
    "$client = New-Object System.Net.WebClient",
    "$client.Headers.Add('User-Agent', '@bloret-crew/blora-agent')",
    proxySetup,
    "try {",
    `  $client.DownloadFile(${powershellQuote(url)}, ${powershellQuote(destinationPath)})`,
    "} finally {",
    "  $client.Dispose()",
    "}",
  ].filter(Boolean).join("\n");
  return ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script];
}

function curlArgs(url, destinationPath) {
  return [
    "--fail",
    "--location",
    "--silent",
    "--show-error",
    "--retry", String(MAX_ATTEMPTS - 1),
    "--retry-delay", "2",
    "--continue-at", "-",
    "--connect-timeout", "20",
    "--speed-limit", "1024",
    "--speed-time", "60",
    "--output", destinationPath,
    url,
  ];
}

function download(url, destinationPath, redirects = 0) {
  if (redirects > 8) return Promise.reject(new Error("too many redirects"));
  return new Promise((resolve, reject) => {
    let output = null;
    let settled = false;
    const finish = (error) => {
      if (settled) return;
      settled = true;
      if (error && output) output.destroy();
      reject(error);
    };
    const requestFn = new URL(url).protocol === "http:" ? httpRequest : httpsRequest;
    const req = requestFn(
      url,
      {
        headers: {
          Accept: "application/octet-stream",
          Connection: "keep-alive",
          "User-Agent": "@bloret-crew/blora-agent",
        },
        timeout: DOWNLOAD_TIMEOUT_MS,
      },
      (response) => {
        if ([301, 302, 303, 307, 308].includes(response.statusCode)) {
          response.resume();
          const location = response.headers.location;
          if (!location) return finish(new Error(`redirect missing location header (HTTP ${response.statusCode})`));
          return download(new URL(location, url).toString(), destinationPath, redirects + 1).then(resolve, reject);
        }
        if (response.statusCode !== 200) {
          response.resume();
          return finish(new Error(`download failed with HTTP ${response.statusCode}`));
        }
        const file = createWriteStream(destinationPath);
        output = file;
        pipeline(response, file).then(() => {
          if (!settled) {
            settled = true;
            resolve();
          }
        }, finish);
      },
    );
    req.on("timeout", () => req.destroy(new Error(`download timed out after ${DOWNLOAD_TIMEOUT_MS / 1000}s`)));
    req.on("error", finish);
    req.end();
  });
}

async function withRetries(label, destinationPath, run, options = {}) {
  const attempts = options.attempts ?? MAX_ATTEMPTS;
  const retryDelayMs = options.retryDelayMs ?? 1_000;
  let lastError;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      await run();
      return;
    } catch (error) {
      lastError = error;
      if (error.code === "ENOENT") throw error;
      try { rmSync(destinationPath, { force: true }); } catch {}
      if (attempt < attempts) {
        const delay = retryDelayMs * 2 ** (attempt - 1);
        console.error(`${label} attempt ${attempt} failed (${error.message}); retrying in ${delay / 1000}s…`);
        await wait(delay);
      }
    }
  }
  throw lastError;
}

async function downloadWithRetry(url, destinationPath, options = {}) {
  await withRetries("Download", destinationPath, () => download(url, destinationPath), options);
}

async function downloadWithCurl(url, destinationPath) {
  try {
    await execFileAsync("curl", curlArgs(url, destinationPath), { maxBuffer: 1024 * 1024 });
  } catch (error) {
    if (error.code === "ENOENT") {
      const missing = new Error("curl is not available");
      missing.code = "ENOENT";
      throw missing;
    }
    const detail = error.stderr?.trim() || error.message;
    throw new Error(`curl failed: ${detail.split("\n").slice(-1)[0] || error.message}`);
  }
}

async function downloadWithPowerShell(url, destinationPath, options = {}) {
  const env = options.env ?? process.env;
  const args = powershellDownloadArgs(url, destinationPath, proxyUrl(env));
  await withRetries(
    "PowerShell download",
    destinationPath,
    async () => {
      try {
        await execFileAsync("powershell.exe", args, {
          maxBuffer: 1024 * 1024,
          timeout: POWERSHELL_TIMEOUT_MS,
        });
      } catch (error) {
        if (error.code === "ENOENT") {
          const missing = new Error("powershell.exe is not available");
          missing.code = "ENOENT";
          throw missing;
        }
        const detail = (error.stderr?.trim() || error.message || "").split("\n").slice(-1)[0];
        throw new Error(`powershell failed: ${detail || error.message}`);
      }
    },
    { attempts: 3, retryDelayMs: options.retryDelayMs ?? 2_000 },
  );
}

async function downloadBinary(url, destinationPath, options = {}) {
  const platform = options.platform ?? process.platform;
  const env = options.env ?? process.env;
  const nodeDownload = options.nodeDownload ?? ((target, file) => downloadWithRetry(target, file));
  const curlDownload = options.curlDownload ?? downloadWithCurl;
  const powershellDownload = options.powershellDownload
    ?? ((target, file) => downloadWithPowerShell(target, file, { env }));

  const steps = [];
  if (hasProxyEnvironment(env)) {
    console.error("Proxy environment detected; downloading with system downloader…");
    steps.push(["curl", curlDownload]);
    if (platform === "win32") steps.push(["powershell", powershellDownload]);
    steps.push(["node", nodeDownload]);
  } else {
    steps.push(["node", nodeDownload]);
    steps.push(["curl", curlDownload]);
    if (platform === "win32") steps.push(["powershell", powershellDownload]);
  }

  const errors = [];
  for (const [name, run] of steps) {
    try { rmSync(destinationPath, { force: true }); } catch {}
    try {
      await run(url, destinationPath);
      return;
    } catch (error) {
      if (error.code === "ENOENT") {
        errors.push(`${name}: not available`);
        continue;
      }
      errors.push(`${name}: ${error.message}`);
      if (name === "node") {
        console.error(`Node download failed (${error.message}); trying alternative downloader…`);
      } else {
        console.error(`${name} download failed (${error.message}); trying next method…`);
      }
    }
  }
  throw new Error(errors.join("; "));
}

async function extract(archive, target) {
  if (process.platform === "win32") {
    const { execFile } = require("node:child_process");
    await new Promise((resolve, reject) => {
      execFile(
        "powershell.exe",
        [
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          `Expand-Archive -LiteralPath '${archive.replaceAll("'", "''")}' -DestinationPath '${target.replaceAll("'", "''")}' -Force`,
        ],
        (error) => (error ? reject(error) : resolve()),
      );
    });
    return;
  }
  const { execFile } = require("node:child_process");
  await new Promise((resolve, reject) => {
    execFile("tar", ["-xzf", archive, "-C", target], (error) => (error ? reject(error) : resolve()));
  });
}

async function main() {
  if (process.env.BLORA_SKIP_BINARY_DOWNLOAD === "1" || existsSync(destination)) return;
  const asset = platformAsset();
  const archive = path.join(tmpdir(), `blora-${process.pid}-${asset}`);
  const target = path.join(tmpdir(), `blora-${process.pid}`);
  mkdirSync(target, { recursive: true });
  const url = releaseDownloadUrl(asset);
  try {
    console.log(`Downloading Blora ${version} for ${process.platform}/${process.arch}…`);
    await downloadBinary(url, archive);
    await extract(archive, target);
    const extracted = path.join(target, executable);
    if (!existsSync(extracted)) throw new Error(`release archive does not contain ${executable}`);
    try {
      copyFileSync(extracted, destination);
      unlinkSync(extracted);
    } catch (error) {
      throw new Error(`could not install binary: ${error.message}`);
    }
    if (process.platform !== "win32") chmodSync(destination, 0o755);
    console.log("Blora installed.");
  } catch (error) {
    console.error(`Blora binary download failed: ${error.message}`);
    console.error(`Install the binary from https://github.com/${repo}/releases/tag/v${version}`);
    console.error(
      "If GitHub is unreachable, retry with a proxy (HTTPS_PROXY=http://127.0.0.1:7890) "
        + "or a mirror URL (BLORA_DOWNLOAD_URL=https://mirror.example.com/blora-...tar.gz).",
    );
    process.exitCode = 1;
  } finally {
    try { rmSync(archive, { force: true }); } catch {}
    try { rmSync(target, { recursive: true, force: true }); } catch {}
  }
}

if (require.main === module) {
  main();
}

module.exports = {
  platformAsset,
  releaseDownloadUrl,
  curlArgs,
  hasProxyEnvironment,
  proxyUrl,
  powershellDownloadArgs,
  download,
  downloadWithRetry,
  downloadWithCurl,
  downloadWithPowerShell,
  downloadBinary,
};
