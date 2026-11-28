# Browser application SDK

The browser entry is origin-bound Fetch/SSE code. Serve it from the same origin
as the application API. It does not run binaries, accept daemon bearers, or
redirect to another origin. The SDK-only gateway and loopback daemon are not
application backends.

## Node reference adapter

Mount `createApplicationBackend` from `@bloret-crew/blora-agent-sdk/application-backend`
on your application server, for example:

```js
const backend = createApplicationBackend({
  origin: "https://app.example.com",
  dataDirectory: "/srv/private/blora-data",
  authenticate: async request => (await sessions.fromCookie(request))?.userId ?? null,
  agentOptions: async userId => ({
    profile: "web",
    provider: await modelConfigFor(userId),
  }),
});
// Delegate requests beneath /api/blora/ to backend.handle(req, res).
```

`sessions` and `modelConfigFor` are host application functions. Return a stable
tenant identity from a validated cookie (Secure, HttpOnly, SameSite); do not
accept an identity from the request body. The adapter requires the configured
`Origin` and `X-Blora-App-Request: 1` for POSTs, disallows foreign Origins, and
does not enable CORS. Use HTTPS and a trusted reverse proxy in production.

The adapter uses one stdio child and private SQLite database per principal. Use
one backend process per data directory. Provide request/connection quotas and a
deployment-specific isolation boundary. For `profile: "full"`, use a dedicated
absolute workspace and an OS sandbox or container per trust domain. The sidecar
alone does not isolate files, processes or environment variables; do not enable
full tools for mutually untrusted principals in a shared process environment.
Configure credentials and tools only on the server. Call `await backend.close()`
on shutdown. Approval defaults to deny: allowing a pending request also requires
an affirmative `authorizeApproval` result from the host; timeouts deny approval
or dismiss input. Approval checks should inspect the server-side request, not
trust the browser's `allow` alone.

## HTTP contract

All paths are relative to the API prefix (`/api/blora` by default). POSTs use
JSON. Session creation accepts only `title`; run submission accepts a prompt and
request ID, not a provider, path, tool permission or model credential.

| Method and path | Result |
|---|---|
| `GET /sessions` | Session IDs and titles for this principal |
| `POST /sessions` | Creates a session, returns `{id}` |
| `GET /sessions/:id` | ID, transcript and last sequence (not raw projection) |
| `POST /sessions/:id/runs` | Accepts `{request_id,prompt}`; same ID and prompt reuse the original request |
| `GET /sessions/:id/runs/:request_id` | `running`, `succeeded`, `failed`, `cancelled` or `interrupted` |
| `POST /sessions/:id/runs/:request_id/cancel` | Requests cancellation only for this active request |
| `POST /sessions/:id/cancel` | Cancels the current session run; prefer the request-scoped endpoint |
| `GET /sessions/:id/events?after=N` | SSE `id` and JSON `data`, exclusive cursor, canonical sequence preserved; nonpublic payloads are omitted |
| `GET /sessions/:id/pending` | Pending input and approval IDs and display details |
| `POST /sessions/:id/pending/:id/approval` | `{allow:boolean}`, also checked against host policy |
| `POST /sessions/:id/pending/:id/input` | `{answer:string|null}` |
| `POST /sessions/:id/runs/:request_id/review` | `{reviewed:true}` after a human checks an interruption |

Keep the last consumed event sequence and reconnect with it, or use
`session.events({ reconnect: true, signal })`. The stream tails the entire
session; break on a relevant terminal event or abort it when the UI closes.
Use `run.wait()` for the terminal status even when the SSE stream disconnects.

Before starting a run, the adapter records its request and prompt digest. Upon
restart a still-running request is marked `interrupted`, not retried. Inspect
the session history and check any external side effects through trusted host
tools before acknowledging it. An acknowledgement allows a **new** request; it
does not replay the interrupted one. The reference ledger protects process
restarts, not concurrent writers or storage loss.
