#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

# Browser service tests need a local Chrome/Chromium. Skip them only when no
# browser is installed, so CI with Chrome still exercises the real CDP path.
if command -v google-chrome >/dev/null 2>&1 \
  || command -v google-chrome-stable >/dev/null 2>&1 \
  || command -v chromium >/dev/null 2>&1 \
  || command -v chromium-browser >/dev/null 2>&1 \
  || [ -n "${BLORA_BROWSER:-}" ]; then
  if [ -z "${BLORA_BROWSER_NO_SANDBOX:-}" ] && [ "$(id -u)" = "0" ]; then
    export BLORA_BROWSER_NO_SANDBOX=1
  fi
  cargo test -p blora-browser --locked
else
  echo "skipping blora-browser CDP tests: no Chrome/Chromium found"
fi

cargo test -p blora-tools --lib --locked
if command -v node >/dev/null 2>&1; then
  node --test web/ba-browser-geometry.test.js
fi

# Full Web UI E2E needs a running Blora web server, a fixture server and a
# Chrome remote debugging endpoint; CI can opt in by exporting these variables.
if [ "${BLORA_BROWSER_E2E:-0}" = "1" ]; then
  node scripts/web-browser-panel-e2e.cjs
fi
