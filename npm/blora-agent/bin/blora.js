#!/usr/bin/env node

const { existsSync } = require("node:fs");
const { spawn } = require("node:child_process");
const path = require("node:path");

const CONNECT_HELP_FOOTER = `
CrewRouter Connector:
  blora connect pair --server <url> --code <code> [--name <name>]
  blora connect start [--background]
  blora connect stop
  blora connect status
  blora connect doctor
  blora connect logout

Single-package quickstart:
  npm install -g @bloret-crew/blora-agent
  blora daemon start --background
  blora connect pair --server https://crew.example.com --code <CODE>
  blora connect start --background
`;

const args = process.argv.slice(2);

function spawnManaged(command, commandArgs, extraEnv = {}, onSuccessExit = null) {
  const child = spawn(command, commandArgs, {
    stdio: "inherit",
    windowsHide: true,
    env: { ...process.env, ...extraEnv },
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
  const connectorEntry = path.join(__dirname, "..", "connector", "bin", "blora-connector.js");
  if (!existsSync(connectorEntry)) {
    console.error("Built-in connector runtime is missing. Reinstall @bloret-crew/blora-agent.");
    process.exit(1);
  }
  spawnManaged(process.execPath, [connectorEntry, ...args.slice(1)], {
    BLORA_CONNECT_COMMAND: "blora connect",
  });
} else {
  const binary = path.join(__dirname, "..", "bin", process.platform === "win32" ? "blora.exe" : "blora");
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
