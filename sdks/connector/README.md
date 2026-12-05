# @bloret-crew/blora-connector

Local outbound connector CLI that attaches to an existing Blora Daemon on loopback and connects outbound over `wss://` to a CrewRouter relay server.

## Install

```bash
npm install -g @bloret-crew/blora-connector@beta
```

## Quick Start

1. Start your local Blora Daemon (the connector never auto-starts it):

```bash
blora daemon start --background
```

2. Generate a pairing code in the CrewRouter Web UI, then pair this machine:

```bash
blora-connector pair --server https://crew.example.com --code <PAIRING_CODE> --name my-workstation
```

3. Start the connector:

```bash
blora-connector start
```

## Commands

- `blora-connector pair --server <https://...> --code <code> [--name <name>]` — Exchange a CrewRouter pairing code for a connector token and save config (`0600`).
- `blora-connector start` — Attach to the local Daemon and connect outbound to CrewRouter with exponential backoff + jitter on reconnect.
- `blora-connector status` — Show pairing status (token prefix only) and check local Daemon reachability.
- `blora-connector doctor` — Verify Node.js version, config permissions, token presence, WebSocket URL, and Daemon capabilities.
- `blora-connector logout` — Remove local connector credentials (`~/.config/blora/connector.json`).

## Configuration & Environment Overrides

Default config path: `~/.config/blora/connector.json` (mode `0600`).

- `BLORA_CONNECTOR_CONFIG` — Override config file path.
- `BLORA_CONNECTOR_TOKEN` — Override connector Bearer token.
- `BLORA_CONNECTOR_WS_URL` — Override CrewRouter WebSocket URL (`wss://...`).
- `BLORA_HOME` — Override local Daemon home directory (default `~/.blora`).
- `BLORA_DAEMON_ENDPOINT` & `BLORA_DAEMON_TOKEN` — Explicit loopback Daemon `{ endpoint, token }` (for Windows or environments without local discovery).

## Troubleshooting

- **Daemon unreachable**: Run `blora daemon start --background` and verify with `blora-connector doctor`.
- **401 / 403 / 1008 on connect**: The connector token was revoked or expired in CrewRouter. Re-pair with `blora-connector pair`.
- **Revoking access**: Run `blora-connector logout` locally and revoke the connector in the CrewRouter Web UI.

## Security Boundaries

- **Outbound only**: Opens no inbound listening ports; Daemon stays on loopback.
- **Credential isolation**: Never sends Daemon control tokens (`daemon.control`) or model API keys to CrewRouter.
- **No 2FA/TOTP handling**: User login, 2FA/TOTP, pairing code issuance, and token revocation belong solely to CrewRouter.
- **Fail-closed approvals**: On `SIGINT`, `SIGTERM`, or WebSocket disconnect, all pending approvals are denied and pending inputs are dismissed; interrupted runs are never auto-replayed.
- **Header-only auth**: The connector Bearer token is sent only in the `Authorization` header, never in the URL, and logs print only a short prefix.

## License

GPL-3.0-or-later. See `LICENSE`.
