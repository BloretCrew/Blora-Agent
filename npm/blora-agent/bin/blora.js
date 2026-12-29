#!/usr/bin/env node

const { existsSync, readFileSync, statSync } = require("node:fs");
const { homedir } = require("node:os");
const { spawn } = require("node:child_process");
const path = require("node:path");

const CONNECT_HELP_FOOTER = `
CrewRouter connection:
  blora connect login [--server <url>] [--name <name>] [--model-only]
  blora connect status
  blora connect start
  blora connect stop
  blora connect logout
  blora connect pair --server <url> --code <code> [--name <name>]   (deprecated)

Single-package quickstart:
  npm install -g @bloret-crew/blora-agent
  blora daemon start --background
  blora connect login --server https://crew.example.com
  blora connect start --background
`;

function bloraHome(env = process.env) {
  if (env.BLORA_HOME && env.BLORA_HOME.trim()) return path.resolve(env.BLORA_HOME.trim());
  return path.join(homedir(), ".blora");
}

function resolveStagedBinary(home, env = process.env) {
  if (env.BLORA_DISABLE_STAGED_UPDATE === "1") return null;
  try {
    const activeFile = path.join(home, "updates", "active.json");
    if (!existsSync(activeFile) || !statSync(activeFile).isFile()) return null;
    const pointer = JSON.parse(readFileSync(activeFile, "utf8"));
    const current = String(pointer && pointer.current || "");
    if (!/^[0-9A-Za-z.+-]{1,128}$/.test(current) || current.includes("..")) return null;
    const root = path.resolve(home, "updates", "releases", current);
    const candidate = path.resolve(root, "bin", process.platform === "win32" ? "blora.exe" : "blora");
    if (!candidate.startsWith(root + path.sep)) return null;
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
    return null;
  } catch (_) {
    return null;
  }
}

function main() {
  const args = process.argv.slice(2);
  const home = bloraHome();
  const packagedBinary = path.join(__dirname, process.platform === "win32" ? "blora.exe" : "blora");
  const stagedBinary = resolveStagedBinary(home);
  const binary = stagedBinary || packagedBinary;

  const extraEnv = {
    BLORA_INSTALLER: "npm",
    BLORA_NPM_PACKAGE_DIR: path.resolve(__dirname, ".."),
    BLORA_NPM_WRAPPER: "2",
  };

  function spawnManaged(command, commandArgs, extra = {}, onSuccessExit = null) {
    const child = spawn(command, commandArgs, {
      stdio: "inherit",
      windowsHide: true,
      env: { ...process.env, ...extraEnv, ...extra },
    });
    child.on("error", (error) => {
      console.error(`Unable to start Blora: ${error.message}`);
      process.exit(1);
    });
    child.on("exit", (code, signal) => {
      if (signal) {
        process.kill(process.pid, signal);
        return;
      }
      const exitCode = code ?? 1;
      if (exitCode === 0 && typeof onSuccessExit === "function") {
        onSuccessExit();
      }
      process.exit(exitCode);
    });
  }

  if (args[0] === "connect") {
    if (existsSync(binary)) {
      spawnManaged(binary, args);
    } else {
      const connectorEntry = path.join(__dirname, "..", "connector", "bin", "blora-connector.js");
      if (!existsSync(connectorEntry)) {
        console.error("Built-in connector runtime is missing. Reinstall @bloret-crew/blora-agent.");
        process.exit(1);
      }
      spawnManaged(process.execPath, [connectorEntry, ...args.slice(1)], {
        BLORA_CONNECT_COMMAND: "blora connect",
      });
    }
  } else {
    const isTopLevelHelp = args.length === 1 && (args[0] === "--help" || args[0] === "-h" || args[0] === "help");

    if (!existsSync(binary)) {
      if (isTopLevelHelp) {
        process.stdout.write(
          "Blora native binary is not installed yet (run postinstall or reinstall @bloret-crew/blora-agent).\n"
            + CONNECT_HELP_FOOTER,
        );
        process.exit(0);
      }
      console.error("Blora binary is missing. Reinstall @bloret-crew/blora-agent.");
      process.exit(1);
    }

    spawnManaged(
      binary,
      args,
      {},
      isTopLevelHelp ? () => process.stdout.write(CONNECT_HELP_FOOTER) : null,
    );
  }
}

if (require.main === module) {
  main();
}

module.exports = { resolveStagedBinary, bloraHome };
