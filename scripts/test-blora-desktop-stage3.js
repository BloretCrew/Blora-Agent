// Static regression checks for Blora Agent Desktop stage-three fixes:
// native macOS .app/.dmg and Windows NSIS bundles, bundled daemon startup, and
// removal of the visible daemon connection launch page.
const fs = require('node:fs');
const assert = require('node:assert/strict');

const root = process.cwd();
const read = (relative) => fs.readFileSync(`${root}/${relative}`, 'utf8');

const tauri = JSON.parse(read('crates/blora-desktop/tauri.conf.json'));
assert.ok(tauri.bundle.targets.includes('dmg'), 'macOS dmg target must be configured');
assert.ok(tauri.bundle.targets.includes('nsis'), 'Windows NSIS target must be configured');
assert.ok(tauri.bundle.externalBin.includes('bin/blora'), 'daemon sidecar must be bundled');
assert.ok(tauri.bundle.macOS?.minimumSystemVersion, 'macOS bundle settings must exist');
assert.equal(tauri.bundle.windows?.nsis?.installMode, 'currentUser', 'NSIS must install per-user');
assert.equal(tauri.bundle.icon?.[0], 'icons/icon.png', 'high-resolution icon.png must lead bundle icons for default window icon');
for (const icon of tauri.bundle.icon || []) {
  const bytes = fs.readFileSync(`${root}/crates/blora-desktop/${icon}`);
  assert.ok(bytes.length > 0, `desktop icon must be non-empty: ${icon}`);
}
const pngHeader = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
for (const png of ['icons/32x32.png', 'icons/128x128.png', 'icons/128x128@2x.png', 'icons/icon.png']) {
  const bytes = fs.readFileSync(`${root}/crates/blora-desktop/${png}`);
  assert.deepEqual([...bytes.subarray(0, 8)], pngHeader, `${png} must be a PNG`);
}
assert.deepEqual(
  fs.readFileSync(`${root}/crates/blora-desktop/icons/icon.png`),
  fs.readFileSync(`${root}/web/brand/avatar.png`),
  'desktop and web brand icons must use the same image',
);
assert.deepEqual(
  fs.readFileSync(`${root}/crates/blora-desktop/icons/icon.ico`),
  fs.readFileSync(`${root}/web/favicon.ico`),
  'desktop and web .ico favicons must use the same multi-size icon.ico',
);

const html = read('crates/blora-desktop/dist/index.html');
assert.ok(!/正在连接|重新连接|启动后台服务|<script/i.test(html), 'bundled document must not be a connection status page');
assert.ok(!fs.existsSync(`${root}/crates/blora-desktop/dist/launch.js`), 'visible launch script must be removed');
assert.ok(!fs.existsSync(`${root}/crates/blora-desktop/dist/launch.css`), 'visible launch stylesheet must be removed');
assert.ok(!fs.existsSync(`${root}/crates/blora-desktop/capabilities/main.json`), 'launch-page command capability must be removed');

const host = read('crates/blora-desktop/src/host.rs');
assert.ok(host.includes('ensure_service('), 'host must ensure the local service automatically');
assert.ok(host.includes('spawn_connection('), 'host must connect before showing the window');
assert.ok(host.includes('service::install('), 'host must register the bundled daemon when no service exists');
assert.ok(!host.includes('reset_to_launch'), 'host must not navigate to a launch status page');
assert.ok(!host.includes('reset_to_launch') && !host.includes('launch_page_url'), 'launch page navigation must be removed');
assert.ok(!host.includes('正在连接本机'), 'no connection-status copy in host');
assert.ok(host.includes('on_page_finished'), 'window presentation waits for page load');
assert.ok(host.includes('window_builder.icon(icon)'), 'main window must set its icon explicitly');

const workflow = read('.github/workflows/release.yml');
assert.ok(workflow.includes('bundle: dmg'), 'release workflow must build macOS dmg bundles');
assert.ok(workflow.includes('bundle: nsis'), 'release workflow must build Windows NSIS installers');
assert.ok(workflow.includes('@tauri-apps/cli@2.12.0'), 'release workflow must pin the matching Tauri CLI');
assert.ok(workflow.includes('tauri build --ci'), 'release workflow must run Tauri bundling');
assert.ok(workflow.includes('bin/blora-${{ matrix.target }}'), 'release workflow must stage the daemon sidecar');
assert.ok(workflow.includes('blora-desktop-*.dmg'), 'release workflow must upload dmg artifacts');
assert.ok(workflow.includes('blora-desktop-*.app.tar.gz'), 'release workflow must upload app archives');
assert.ok(workflow.includes('blora-desktop-*-setup.exe'), 'release workflow must upload Windows setup installers');

console.log('PASS: stage-three desktop packaging, startup and launch-page checks');
