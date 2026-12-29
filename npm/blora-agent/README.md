# @bloret-crew/blora-agent

Blora Agent CLI installer and built-in CrewRouter connector for Linux, macOS, and Windows.

## Install

```bash
npm install -g @bloret-crew/blora-agent
blora --help
```

The package downloads the matching `blora` executable from the GitHub release for the package version. Set `BLORA_SKIP_BINARY_DOWNLOAD=1` when creating a package archive without downloading a binary.

If GitHub is slow or unreachable, the installer retries and resumes downloads; on Windows it also falls back to PowerShell when `curl` is unavailable. You can also point it at a proxy or mirror:

```bash
HTTPS_PROXY=http://127.0.0.1:7890 npm install -g @bloret-crew/blora-agent@beta
# or use a mirror for the release archive
BLORA_DOWNLOAD_URL=https://mirror.example.com/blora-27.0.0-beta.5-macos-x86_64.tar.gz \
  npm install -g @bloret-crew/blora-agent@beta
```

`BLORA_DOWNLOAD_BASE_URL` replaces the default `https://github.com/BloretCrew/Blora-Agent/releases/download` base URL.

## Automatic Updates

Starting with this wrapper, `blora` checks GitHub Releases in the background (default channel: `stable`), downloads and SHA-256-verifies new versions into `~/.blora/updates/releases/<version>/`, and switches to them via `~/.blora/updates/active.json` when the daemon is idle or on its next start. The wrapper does not run `npm install -g` or modify `node_modules` during background updates.

```bash
blora update                 # show current version, channel and staged status
blora update check           # check for a new release now
blora update config --mode notify   # staged (default) | notify | off
blora update config --channel beta  # stable (default) | beta
blora update now --yes       # download and apply immediately (restarts daemon)
blora update rollback --yes  # roll back to the previous version
```

Set `BLORA_DISABLE_AUTOUPDATER=1` to disable automatic background updates, or `BLORA_DISABLE_STAGED_UPDATE=1` to run the binary bundled inside the npm package instead of the staged one. See `docs/operations/auto-update.md` in the main repository for details.

## CrewRouter Connector Quickstart

Install a single package and use only the `blora` command:

```bash
npm install -g @bloret-crew/blora-agent
blora daemon start --background
blora connect pair --server https://crew.example.com --code <PAIRING_CODE> --name my-workstation
blora connect start --background
```

### Connector Commands

- `blora connect pair --server <url> --code <code> [--name <name>]` — Pair with CrewRouter and save credentials (`0600`). Does not auto-connect by default.
- `blora connect start [--background]` — Attach to the local loopback daemon and connect outbound to CrewRouter with exponential backoff + jitter on reconnect.
- `blora connect stop` — Gracefully stop the background connector process.
- `blora connect status` — Show pairing config, background process PID/log status, and local daemon reachability.
- `blora connect doctor` — Verify Node.js version, `0600` config permissions, token presence, WebSocket URL, and local daemon capabilities.
- `blora connect logout` — Remove local connector credentials (`~/.config/blora/connector.json`).

`blora-connector` is retained as a compatibility alias for `blora connect`.

### Security Model

- The local daemon remains bound to loopback only (`127.0.0.1` / `[::1]`).
- Connector `crc_` tokens are stored in `~/.config/blora/connector.json` (`0600`) and kept separate from the daemon control token.
- Revoking or rotating a connector token disconnects immediately without reconnecting.
- Disconnecting denies pending approvals/inputs and marks interrupted runs as `interrupted` without automatic replay.

Blora Agent is a local-first Code, Work, and Agent harness. See the [main repository](https://github.com/BloretCrew/Blora-Agent) for configuration, providers, security, and usage.

## License

GPL-3.0-or-later. The full license is included in this package and in the repository.
