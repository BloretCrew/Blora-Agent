const assert = require("node:assert/strict");
const { mkdtempSync, readFileSync, rmSync } = require("node:fs");
const { createServer } = require("node:http");
const { tmpdir } = require("node:os");
const path = require("node:path");
const test = require("node:test");
const {
  platformAsset,
  releaseDownloadUrl,
  curlArgs,
  hasProxyEnvironment,
  proxyUrl,
  powershellDownloadArgs,
  download,
  downloadWithRetry,
  downloadBinary,
} = require("../bin/install.js");

const { version } = require("../package.json");
const asset = (name) => `blora-${version}-${name}`;

test("release asset names match the release workflow", () => {
  assert.equal(platformAsset("linux", "x64"), asset("linux-x86_64.tar.gz"));
  assert.equal(platformAsset("darwin", "x64"), asset("macos-x86_64.tar.gz"));
  assert.equal(platformAsset("darwin", "arm64"), asset("macos-aarch64.tar.gz"));
  assert.equal(platformAsset("win32", "x64"), asset("windows-x86_64.zip"));
});

test("unsupported platforms are rejected", () => {
  assert.throws(() => platformAsset("freebsd", "x64"), /unsupported platform: freebsd/);
});

test("release download URL supports mirror overrides", () => {
  const saved = {
    BLORA_DOWNLOAD_URL: process.env.BLORA_DOWNLOAD_URL,
    BLORA_DOWNLOAD_BASE_URL: process.env.BLORA_DOWNLOAD_BASE_URL,
  };
  try {
    delete process.env.BLORA_DOWNLOAD_URL;
    delete process.env.BLORA_DOWNLOAD_BASE_URL;
    assert.equal(
      releaseDownloadUrl("blora-1.0.0-linux-x86_64.tar.gz"),
      `https://github.com/BloretCrew/Blora-Agent/releases/download/v${version}/blora-1.0.0-linux-x86_64.tar.gz`,
    );
    process.env.BLORA_DOWNLOAD_BASE_URL = "https://mirror.example.com/releases/";
    assert.equal(
      releaseDownloadUrl("blora-1.0.0-linux-x86_64.tar.gz"),
      `https://mirror.example.com/releases/v${version}/blora-1.0.0-linux-x86_64.tar.gz`,
    );
    process.env.BLORA_DOWNLOAD_URL = "https://mirror.example.com/custom.tar.gz";
    assert.equal(releaseDownloadUrl("blora-1.0.0-linux-x86_64.tar.gz"), "https://mirror.example.com/custom.tar.gz");
  } finally {
    for (const [key, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
});

test("curl download resumes partial files and retries stalls", () => {
  const args = curlArgs("https://example.com/blora.tar.gz", "/tmp/blora.tar.gz");
  assert.ok(args.includes("--continue-at"));
  assert.ok(args.includes("--retry"));
  assert.ok(args.includes("--speed-time"));
  assert.equal(args[args.length - 1], "https://example.com/blora.tar.gz");
  assert.equal(args[args.indexOf("--output") + 1], "/tmp/blora.tar.gz");
});

test("proxy environment detection", () => {
  assert.equal(hasProxyEnvironment({ HTTPS_PROXY: "http://127.0.0.1:7890" }), true);
  assert.equal(hasProxyEnvironment({ all_proxy: "socks5://127.0.0.1:1080" }), true);
  assert.equal(hasProxyEnvironment({ HTTPS_PROXY: "  " }), false);
  assert.equal(hasProxyEnvironment({}), false);
  assert.equal(
    proxyUrl({ HTTP_PROXY: "http://127.0.0.1:7890", HTTPS_PROXY: "http://127.0.0.1:7891" }),
    "http://127.0.0.1:7891",
  );
});

test("powershell fallback enables TLS 1.2 and honors HTTP proxies", () => {
  const args = powershellDownloadArgs(
    "https://example.com/blora's.zip",
    "C:\\Users\\me\\AppData\\Local\\Temp\\blora.zip",
    "http://127.0.0.1:7890",
  );
  assert.equal(args[0], "-NoProfile");
  const script = args[args.length - 1];
  assert.ok(script.includes("Tls12"));
  assert.ok(script.includes("DownloadFile"));
  assert.ok(script.includes("blora''s.zip"));
  assert.ok(script.includes("New-Object System.Net.WebProxy('http://127.0.0.1:7890')"));

  const direct = powershellDownloadArgs("https://example.com/a.zip", "C:\\tmp\\a.zip");
  assert.ok(!direct[direct.length - 1].includes("WebProxy"));
});

test("node download retries after a connection reset", async (t) => {
  const body = Buffer.from("retried blora binary");
  let requests = 0;
  const server = createServer((req, res) => {
    requests += 1;
    if (requests === 1) {
      req.socket.destroy();
      return;
    }
    res.writeHead(200, { "content-type": "application/octet-stream" });
    res.end(body);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const dir = mkdtempSync(path.join(tmpdir(), "blora-install-retry-"));
  t.after(() => {
    server.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const destination = path.join(dir, "blora.zip");
  const { port } = server.address();
  await downloadWithRetry(`http://127.0.0.1:${port}/asset`, destination, {
    attempts: 3,
    retryDelayMs: 10,
  });
  assert.equal(requests, 2);
  assert.deepEqual(readFileSync(destination), body);
});

test("windows download falls back to powershell when curl is unavailable", async (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "blora-install-fallback-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const calls = [];
  const curlMissing = Object.assign(new Error("curl is not available"), { code: "ENOENT" });
  await downloadBinary("https://example.com/blora.zip", path.join(dir, "blora.zip"), {
    platform: "win32",
    env: {},
    nodeDownload: async () => {
      calls.push("node");
      throw new Error("socket hang up");
    },
    curlDownload: async () => {
      calls.push("curl");
      throw curlMissing;
    },
    powershellDownload: async () => {
      calls.push("powershell");
    },
  });
  assert.deepEqual(calls, ["node", "curl", "powershell"]);
});

test("proxy environment uses curl then powershell before node on windows", async (t) => {
  const dir = mkdtempSync(path.join(tmpdir(), "blora-install-proxy-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const calls = [];
  const curlMissing = Object.assign(new Error("curl is not available"), { code: "ENOENT" });
  await downloadBinary("https://example.com/blora.zip", path.join(dir, "blora.zip"), {
    platform: "win32",
    env: { HTTPS_PROXY: "http://127.0.0.1:7890" },
    nodeDownload: async () => {
      calls.push("node");
    },
    curlDownload: async () => {
      calls.push("curl");
      throw curlMissing;
    },
    powershellDownload: async () => {
      calls.push("powershell");
    },
  });
  assert.deepEqual(calls, ["curl", "powershell"]);
});

test("download follows redirects and writes the response body", async (t) => {
  const body = Buffer.from("hello blora binary");
  const server = createServer((req, res) => {
    if (req.url === "/redirect") {
      res.writeHead(302, { location: "/asset" });
      res.end();
      return;
    }
    if (req.url === "/asset") {
      res.writeHead(200, { "content-type": "application/octet-stream" });
      res.end(body);
      return;
    }
    res.writeHead(404);
    res.end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const dir = mkdtempSync(path.join(tmpdir(), "blora-install-test-"));
  t.after(() => {
    server.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const destination = path.join(dir, "blora.tar.gz");
  const { port } = server.address();
  await download(`http://127.0.0.1:${port}/redirect`, destination);
  assert.deepEqual(readFileSync(destination), body);
  await assert.rejects(
    () => download(`http://127.0.0.1:${port}/missing`, path.join(dir, "missing.tar.gz")),
    /HTTP 404/,
  );
});
