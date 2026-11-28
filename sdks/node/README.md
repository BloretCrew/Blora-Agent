# @bloret-crew/blora-agent-sdk

Node.js/TypeScript client for the Blora Agent stdio protocol.

## Install

```bash
npm install @bloret-crew/blora-agent-sdk
```

`Agent.start()` runs the full SDK over the local stdio protocol. It currently
requires a compatible `blora` executable, resolved from `binaryPath`,
`BLORA_BIN`, or `PATH`; package-managed CLI distribution is not yet available.
The optional `@bloret-crew/blora-agent` installer provides that executable.

Use `openAgent()` only with an explicit `mode`: `managed` starts a private
stdio Agent, `local` attaches to an existing local daemon, `remote` connects to
a configured HTTPS gateway, and `embedded` starts the restricted worker.
These modes do not share session state or workspace, and there is no automatic
daemon discovery or fallback through `openAgent()`. Existing
`DaemonAgent.connect()` and `Agent.start()` APIs remain available.

| Mode | Status and prerequisites | Execution boundary |
| --- | --- | --- |
| Local daemon | Added in this source tree, not in the published `27.0.0-beta`. Requires a running protocol v1 daemon; no CLI invocation or PATH dependency in the SDK process. | Existing daemon owns all sessions, tools, credentials, and filesystem operations. |
| Legacy stdio | `Agent.start()` requires a compatible `blora sdk --stdio` binary.  | Starts a subprocess, not an OS sandbox. |
| Remote gateway | `DaemonAgent.connect({ mode: "remote", endpoint, getToken })` requires an existing SDK-only gateway behind verified HTTPS. | Tools and model access run on the server. No local daemon token or local workspace is sent. |
| Restricted worker | `EmbeddedAgent.start({ mode: "embedded", model, provider })` requires a packaged Linux x64/arm64 worker (Linux kernel 5.9+ with seccomp and `close_range` enabled). No Blora CLI or daemon is needed. | The worker runs a bounded Agent Loop with no host file, network, or process access after sandbox initialization; model and explicitly registered tool callbacks run in the host app. |

The local, remote and embedded modes are included starting with `27.0.0-beta.1`. Hosts can use `openAgent(options)` to select `local`, `remote`, or `embedded` through one entry point. Modes are explicit and do not fall back to one another.

### Attach to a local daemon

Requires Node.js 18.17 or newer and a daemon started separately, for example `blora daemon start --background`. Use an explicit daemon home on Unix or pass `{ mode: "local", endpoint, token }` with a numeric loopback address and credentials supplied securely by the host. Discovery is not implemented on Windows; the explicit connection does not need discovery.

```js
import { randomUUID } from "node:crypto";
import { DaemonAgent } from "@bloret-crew/blora-agent-sdk";

const agent = await DaemonAgent.connect({ mode: "local", home: process.env.BLORA_HOME });
try {
  const session = await agent.createSession({ title: "Host integration" });
  const requestId = randomUUID(); // Persist this before submitting if reconnection is required.
  const run = await session.run("Say hello", { requestId, mock: true });
  console.log(await run.wait());
} finally {
  agent.close();
}
```

`session.events({ after })` streams **session-wide** events, not just one run. Save the last processed sequence to resume; snapshots and heartbeats are not yielded. Use `session.runByRequestId(requestId)` after reconnecting to check a prior submission. `interrupted` means the outcome and any external side effects may be unknown; do not automatically submit a replacement. `session.cancelActiveRun()` targets whichever run is currently active in the session; it is not safe to use as a delayed cancellation of a specific historical run.

The SDK does not register a TUI presence lease or call daemon stop/cancel when closed. The local bearer has broad authority, including daemon administration; keep it inside a trusted backend, never in browser code, logs, or model context. Do not forward it to a remote gateway. For untrusted workloads, a separate Node subprocess or an existing daemon does not provide host isolation.

### Connect to a remote gateway

Use a dedicated home and workspace for the gateway. Provision a dedicated gateway user while the service is stopped, then start the SDK-only listener:

```sh
blora --home /srv/blora-sdk/state user add app-integration
BLORA_HOME=/srv/blora-sdk/state blora --home /srv/blora-sdk/state gateway --sdk-only --workspace /srv/blora-sdk/workspace --bind 127.0.0.1:8787
```

Terminate TLS in a trusted reverse proxy on the same host. Forward only `/api/sdk/v1/` to the loopback listener and disable response buffering for SSE. Restrict access to a private network or VPN; this is not a public or multi-tenant deployment. The SDK verifies the server certificate and does not follow redirects. A dedicated `blt_` Bearer token authenticates the service user; the gateway checks session ownership. TLS and token authentication are separate requirements. Keep the token in a secret manager and supply it via `getToken`; do not place tokens in URLs, logs, model context, or browser code. Use a dedicated OS identity, dedicated workspace, trusted configuration and separate instances across trust boundaries. The server's run restrictions are not an OS sandbox.

```js
const agent = await DaemonAgent.connect({
  mode: "remote",
  endpoint: "https://blora.internal.example",
  getToken: () => process.env.BLORA_GATEWAY_TOKEN,
});
try {
  const session = await agent.createSession({ title: "Remote job" });
  console.log(await (await session.run("Say hello", { mock: true })).wait());
} finally {
  agent.close();
}
```

The remote server selects its workspace and model configuration (`BLORA_PROVIDER`, `BLORA_MODEL`). An unconfigured gateway defaults to a mock provider; configure a real provider and credentials on the gateway host for production. SDK runs use the native read-only tool policy and the server rejects startup with `BLORA_HOOKS_DIR`, `BLORA_MCP_COMMAND`, `BLORA_WORKTREE`, or `BLORA_NETWORK` set. Runtime bookkeeping, including oversized tool output, may still write files; keep gateway state, workspace and host secrets separate. The SDK does not expose remote daemon administration, local host tool callbacks, or approval bypass. Gateway credentials are not short-lived or scope-limited session tokens. Plan revocation operationally: disable access at the proxy if a credential is lost, then retire the affected dedicated gateway identity or instance before restoring access.

### Run a restricted Agent without installing Blora CLI

```js
import { EmbeddedAgent } from "@bloret-crew/blora-agent-sdk";

const agent = await EmbeddedAgent.start({
  mode: "embedded",
  model: "example",
  provider: async ({ messages }) => ({ text: `Received: ${messages.at(-1).content}` }),
});
try {
  const session = await agent.createSession();
  const run = await session.run("Summarize my input");
  console.log(await run.wait());
} finally {
  await agent.close();
}
```

Pass a trusted `provider` callback to send requests to a real model. The worker receives messages and tool declarations but not model API credentials. No tools are available by default. A host tool must explicitly supply `inputSchema`, `validate(input)`, and `execute(input, { signal })`; add `authorize` for additional per-call policy. Do not register a general-purpose command, path, or network proxy. Callbacks run with **the host app's authority** and may continue their own effects unless they honor the `AbortSignal`. Cancellation stops the worker; it cannot reverse an already-started external action. Session state is bounded and in-memory; this mode is a restricted loop with shared Blora data types, not the complete desktop harness, plugin system, or SQLite daemon. Worker setup failure or unsupported platforms fail without starting another executable from `PATH`.

For a source build, run `npm --prefix sdks/node run build:worker` to stage the release worker before `npm pack` (requires a native Linux Rust toolchain with static glibc development libraries). Use `npm --prefix sdks/node run build:worker -- --debug` for local development, not release distribution. Install the resulting tarball in the host project. Installing a published release with packaged workers requires no postinstall download.

## Web/chat agent (stdio)

```js
import { Agent } from "@bloret-crew/blora-agent-sdk";

const agent = await Agent.start({
  profile: "web",
  provider: {
    kind: "openai-compatible",
    baseUrl: "https://api.example.com/v1",
    apiKey: process.env.MODEL_KEY,
    model: "chat-1",
  },
  tools: [{
    name: "search_docs",
    description: "Search product documentation",
    parameters: {
      type: "object",
      properties: { q: { type: "string" } },
      required: ["q"],
    },
    readOnly: true,
    handler: async ({ q }) => `Results for ${q}`,
  }],
  onApproval: async () => "deny",
  onQuestion: async () => null,
});

const session = await agent.createSession();
const run = await session.run("How do I reset my password?");
for await (const event of run.events()) {
  if (event.type === "assistant.delta") {
    process.stdout.write(event.payload.text ?? "");
  }
}
console.log(await run.wait());
await agent.close();
```

## License

GPL-3.0-or-later. See the repository `LICENSE`.
