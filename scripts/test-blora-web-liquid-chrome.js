'use strict';

// Regression checks for the BloraDesign3 liquid chrome alignment:
// - one glass capsule holds chat identity, workspace/mode and model selectors
// - right-panel add <select> keeps native behavior inside a visual icon wrapper
// - selector labels can shrink inside Blora buttons (.blora-button > * is flex:none)
// - workspace file rows keep intrinsic height and scroll instead of being squashed
// - config/dot files do not all fall back to a gear icon

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const root = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');

const html = read('web/index.html');
const css = read('web/blora-agent.css');
const panelJs = read('web/ba-right-panel.js');

// CrewRouter-style header: standalone identity button with #baDetails popover holding session/model buttons
assert.ok(!html.includes('class="chat-capsule bui-glass"'), 'single capsule wrapper removed');
const headingStart = html.indexOf('<div class="chat-heading">');
const connectorStatusIdx = html.indexOf('id="baConnectorStatus"', headingStart);
assert.ok(headingStart > 0 && connectorStatusIdx > headingStart);
const headingHtml = html.slice(headingStart, connectorStatusIdx);
assert.ok(headingHtml.includes('class="chat-identity"'), 'heading contains chat identity');
assert.ok(headingHtml.includes('popovertarget="baDetails"'), 'identity opens #baDetails popover');
const detailsTag = '<div class="ba-top" id="baDetails" popover>';
const detailsStart = headingHtml.indexOf(detailsTag);
assert.ok(detailsStart > headingHtml.indexOf('</div>'), 'baDetails sits outside .chat-heading');
assert.ok(!headingHtml.slice(0, detailsStart).includes('id="baContextBtn"'), 'context/model buttons are not inside chat-heading');
const detailsHtml = headingHtml.slice(detailsStart);
for (const id of ['baContextBtn', 'baContextSummary', 'baModel', 'baModelPicker']) {
  assert.ok(detailsHtml.includes(`id="${id}"`), `#baDetails contains #${id}`);
}
assert.ok(!headingHtml.includes('id="baSettingsBtn"'), 'no settings button cluttering chat heading');
assert.ok(html.includes('data-open-settings'), 'settings reachable from chat tools menu');

// Right panel add wrapper keeps the native select + hidden input contract
assert.match(html, /class="ba-rp-add-wrap"[\s\S]*?<select id="baRpAdd"[\s\S]*?<\/select>[\s\S]*?class="ba-rp-add-icon"/);

// Rules live in the final liquid section (placed after legacy overrides)
// Composer stays a single-row floating pill (CrewRouter classic), not a two-row card
assert.match(css, /#bloraAgentPage #baComposer\s*\{[^}]*display:\s*flex/);
assert.match(css, /#bloraAgentPage #baComposer \.chat-plus\s*\{\s*order:\s*1/);

// Right-panel liquid fixes are still kept in the trailing section
const liquidSection = css.slice(css.indexOf('右侧本机面板'));
assert.ok(liquidSection.length > 1000, 'right-panel styling section exists');
assert.match(liquidSection, /#baRpEntries\s*\{[^}]*grid-auto-rows:\s*max-content/);
assert.match(liquidSection, /#baRpEntries\s*\{[^}]*align-content:\s*start/);

// File icon mapping behavior
const match = panelJs.match(/function fileIconInfo\(entry\) \{[\s\S]*?\n  \}/);
assert.ok(match, 'fileIconInfo is defined');
const sandbox = vm.createContext({});
vm.runInContext(`${match[0]}; this.fileIconInfo = fileIconInfo;`, sandbox);
const iconOf = name => sandbox.fileIconInfo({ name, directory: false });
assert.equal(sandbox.fileIconInfo({ name: 'src', directory: true }).icon, 'folder-16-regular');
assert.notEqual(iconOf('.gitignore').icon, 'settings-16-regular');
assert.notEqual(iconOf('package.json').icon, 'settings-16-regular');
assert.equal(iconOf('.env.local').icon, 'key-16-regular');
assert.equal(iconOf('package-lock.json').icon, 'lock-closed-16-regular');
assert.equal(iconOf('main.rs').icon, 'code-20-regular');
assert.equal(iconOf('README.md').icon, 'document-text-16-regular');

// Brand icon & name: CrewRouter avatar and name everywhere
const brandBytes = fs.readFileSync(path.join(root, 'web/brand/avatar.png'));
assert.deepEqual([...brandBytes.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 'web/brand/avatar.png is a PNG');
assert.ok(html.includes('<link rel="icon" href="/brand/avatar.png" type="image/png" />'));
assert.ok(html.includes('<link rel="icon" href="/favicon.ico" sizes="any" type="image/x-icon" />'));
assert.ok(html.includes('<link rel="shortcut icon" href="/favicon.ico" type="image/x-icon" />'));
assert.ok(html.includes('<link rel="apple-touch-icon" href="/brand/avatar.png" />'));
const icoBytes = fs.readFileSync(path.join(root, 'web/favicon.ico'));
assert.deepEqual([...icoBytes.subarray(0, 4)], [0x00, 0x00, 0x01, 0x00], 'web/favicon.ico must be a real ICO file');
assert.ok(icoBytes.readUInt16LE(4) > 0, 'web/favicon.ico must contain icon entries');
const loginRs = read('crates/blora-server/src/network_api.rs');
assert.ok(loginRs.includes('href="/favicon.ico" sizes="any" type="image/x-icon"'), 'LAN login page must expose favicon');
assert.ok(html.includes('<title>CrewRouter</title>'));
assert.ok(html.includes('<span id="baChatName">CrewRouter</span>'));
assert.ok(read('web/blora-agent.js').includes("document.getElementById('baChatName').textContent = 'CrewRouter';"));
assert.match(css, /#bloraAgentPage \.chat-avatar\s*\{[^}]*url\("\/brand\/avatar\.png"\)/);
assert.match(css, /#bloraAgentPage #baThread \.ba-bubble--assistant::before\s*\{[^}]*url\("\/brand\/avatar\.png"\)/);
assert.match(css, /#bloraAgentPage #baThread \.ba-bubble--assistant[^\n]*\.ba-markdown::before\s*\{[^}]*content: 'CrewRouter'/);
assert.doesNotMatch(css, /#baThread \.ba-bubble--assistant::before\s*\{[^}]*data:image\/svg\+xml/);

console.log('PASS: BloraDesign3 liquid header, composer and file panel chrome checks');
