const { test } = require("node:test");
const assert = require("node:assert/strict");
const { mkdtempSync, mkdirSync, writeFileSync, rmSync, chmodSync } = require("node:fs");
const { tmpdir } = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const wrapper = path.resolve(__dirname, "..", "bin", "blora.js");

function makeHome() {
  const dir = mkdtempSync(path.join(tmpdir(), "blora-wrapper-test-"));
  return dir;
}

function writeStaged(home, version) {
  const binDir = path.join(home, "updates", "releases", version, "bin");
  mkdirSync(binDir, { recursive: true });
  const bin = path.join(binDir, process.platform === "win32" ? "blora.exe" : "blora");
  if (process.platform === "win32") return bin;
  writeFileSync(bin, "#!/bin/sh\necho staged:$BLORA_NPM_WRAPPER:$BLORA_INSTALLER:\"$@\"\n");
  chmodSync(bin, 0o755);
  writeFileSync(path.join(home, "updates", "active.json"), JSON.stringify({ current: version }));
  return bin;
}

test("wrapper prefers staged binary when active.json points to a valid version", () => {
  const home = makeHome();
  try {
    writeStaged(home, "27.1.0");
    const result = spawnSync(process.execPath, [wrapper, "status"], {
      encoding: "utf8",
      env: { ...process.env, BLORA_HOME: home },
    });
    assert.equal(result.status, 0, result.stderr);
    assert.ok(result.stdout.includes("staged:2:npm:status"), result.stdout);
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

test("wrapper rejects traversal versions in active.json", () => {
  const home = makeHome();
  try {
    mkdirSync(path.join(home, "updates"), { recursive: true });
    writeFileSync(
      path.join(home, "updates", "active.json"),
      JSON.stringify({ current: "../../../etc" }),
    );
    const result = spawnSync(process.execPath, [wrapper, "status"], {
      encoding: "utf8",
      env: { ...process.env, BLORA_HOME: home },
    });
    // Traversal rejected -> falls back to packaged binary which doesn't exist in test tree.
    assert.notEqual(result.status, 0);
    assert.ok(result.stderr.includes("Blora binary is missing"));
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

test("wrapper honors BLORA_DISABLE_STAGED_UPDATE=1", () => {
  const home = makeHome();
  try {
    writeStaged(home, "27.1.0");
    const result = spawnSync(process.execPath, [wrapper, "status"], {
      encoding: "utf8",
      env: { ...process.env, BLORA_HOME: home, BLORA_DISABLE_STAGED_UPDATE: "1" },
    });
    assert.notEqual(result.status, 0);
    assert.ok(result.stderr.includes("Blora binary is missing"));
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});
