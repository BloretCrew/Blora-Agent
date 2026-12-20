const assert = require("node:assert/strict");
const { mkdtempSync, readFileSync, rmSync } = require("node:fs");
const { createServer } = require("node:http");
const { tmpdir } = require("node:os");
const path = require("node:path");
const test = require("node:test");
const { platformAsset, releaseDownloadUrl, curlArgs, hasProxyEnvironment, download } = require("../bin/install.js");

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
