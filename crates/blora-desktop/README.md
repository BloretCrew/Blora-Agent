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

## Packaging requirements

Current release automation builds an unsigned portable archive for each target
containing the Tauri shell, the `blora` CLI, and a `blora-release.json` manifest
with per-file SHA-256 digests. The release workflow also publishes SHA-256
checksum files. These archives are not signed installers, do not include an
update helper, and do not perform system installation.

The desktop lifecycle code can install or update from a verified release
directory, register the current-user service (LaunchAgent, user systemd unit,
or login task), maintain immutable version directories behind stable entry
points, and roll back after failures. Producing signed installers, notarization,
or a packaged update helper would require a separate packaging pipeline and
platform signing identities.
