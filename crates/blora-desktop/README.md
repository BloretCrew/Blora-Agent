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

Desktop packages contain one signed version of the Tauri shell, daemon, web
assets, update helper, and `blora` launcher. Package managers and installers
register the current-user service (LaunchAgent, user systemd unit, or login
task), tray autostart, and command path. Updates use immutable version
directories behind stable entry points. The installer must not replace an
unmanaged `blora` command without reporting the conflict.

These packaging steps require platform signing identities and a packaged
Blora binary. Builds must include the released daemon and `blora`, and must
exercise service installation, update rollback, and uninstall on each target
OS before publishing.
