# Blora Agent Desktop

The desktop shell is a client of the Blora daemon. It does not own sessions,
models, tools, or another configuration directory. A browser and the native
window therefore see the same tasks and can reconnect to the same service.

The service is installed for the current user and outlives the window, tray,
and desktop process. Closing the window hides the client. The `blora` command
runs from the same versioned installation and talks to that service.

## Connection boundary

Native shells call `blora_desktop::discover` with the normal Blora home. They
exchange the daemon's private control credential for a 30-second single-use
URL, load that URL in the WebView, and let the daemon establish a SameSite,
HttpOnly session. The control credential never enters a web request.

Navigation stays on the issuing origin. External links are opened by the
system browser. Desktop privileges and update commands belong in the shell;
the Web UI continues to use the daemon's ordinary workspace and approval
checks.

## Startup

Launching the desktop application is the only step needed to start the local
service. If a healthy service is already running the shell reuses it. Otherwise
it starts the registered current-user service; when no service is registered,
it registers one from the bundled `blora` binary using the same LaunchAgent,
user systemd unit, or Windows login task written by the installer lifecycle.
The WebView stays hidden while the service starts and navigates only after the
daemon issues a one-time session, so no separate connection-status page is
shown. Service failures are reported with a native error dialog instead.

## Packaging requirements

Release automation still publishes unsigned portable archives for each target
containing the Tauri shell, the `blora` CLI, and a `blora-release.json` manifest
with per-file SHA-256 digests, plus SHA-256 checksum files. On macOS it also
builds Tauri `.app`/`.dmg` bundles (the daemon is embedded as a sidecar next to
the shell in `Contents/MacOS`), and on Windows it builds an NSIS installer in
addition to the portable zip archive. The installers are unsigned; signing and
notarization require platform signing identities and are intentionally left to
a signing pipeline.

The desktop lifecycle code can install or update from a verified release
directory, register the current-user service (LaunchAgent, user systemd unit,
or login task), maintain immutable version directories behind stable entry
points, and roll back after failures.
