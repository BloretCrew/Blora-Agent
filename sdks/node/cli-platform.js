import { accessSync, constants } from "node:fs";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const version = require("./package.json").version;
const platforms = new Set(["linux-x64", "darwin-x64", "darwin-arm64", "win32-x64"]);

export function packagedCli() {
  const platform = `${process.platform}-${process.arch}`;
  if (!platforms.has(platform)) return undefined;
  if (platform === "linux-x64") {
    const glibc = process.report.getReport().header.glibcVersionRuntime;
    if (!glibc) return undefined;
    const [major, minor] = glibc.split(".").map(Number);
    if (major < 2 || (major === 2 && minor < 39)) return undefined;
  }
  const name = `@bloret-crew/blora-agent-cli-${platform}`;
  let manifest;
  try {
    manifest = require(`${name}/package.json`);
  } catch (error) {
    if (error.code === "MODULE_NOT_FOUND") return undefined;
    throw error;
  }
  if (manifest.version !== version) throw new Error(`Expected ${name}@${version}, found ${manifest.version}`);
  const path = require.resolve(`${name}/bin/${process.platform === "win32" ? "blora.exe" : "blora"}`);
  accessSync(path, constants.X_OK);
  return { path, version };
}
