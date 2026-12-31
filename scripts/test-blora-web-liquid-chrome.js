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

// CrewRouter-style header: standalone identity button in heading + separate session toolbar below
assert.ok(!html.includes('class="chat-capsule bui-glass"'), 'single capsule wrapper removed');
const headingStart = html.indexOf('<div class="chat-heading">');
const connectorStatusIdx = html.indexOf('id="baConnectorStatus"', headingStart);
assert.ok(headingStart > 0 && connectorStatusIdx > headingStart);
const headingHtml = html.slice(headingStart, connectorStatusIdx);
assert.ok(headingHtml.includes('class="chat-identity"'), 'heading contains chat identity');
assert.ok(headingHtml.includes('id="baSessionBar"'), 'heading region followed by session bar');
const barStart = headingHtml.indexOf('id="baSessionBar"');
assert.ok(barStart > headingHtml.indexOf('</div>'), 'session bar sits outside chat-heading');
const sessionBarHtml = headingHtml.slice(barStart);
for (const id of ['baContextBtn', 'baContextSummary', 'baModel', 'baModelPicker']) {
  assert.ok(sessionBarHtml.includes(`id="${id}"`), `session bar contains #${id}`);
}
assert.ok(!headingHtml.includes('id="baSettingsBtn"'), 'no settings button cluttering chat heading');
assert.ok(html.includes('data-open-settings'), 'settings reachable from chat tools menu');

// Right panel add wrapper keeps the native select + hidden input contract
assert.match(html, /class="ba-rp-add-wrap"[\s\S]*?<select id="baRpAdd"[\s\S]*?<\/select>[\s\S]*?class="ba-rp-add-icon"/);

// Rules live in the final liquid section (placed after legacy overrides)
const liquidSection = css.slice(css.lastIndexOf('BloraDesign3 · 晶液对齐（会话视图最终层）'));
assert.ok(liquidSection.length > 1000, 'final liquid section exists');
assert.match(liquidSection, /#bloraAgentPage \.ba-session-bar\s*\{/);
assert.match(liquidSection, /\.ba-model-picker-label\s*\{[^}]*flex:\s*0 1 auto/);
assert.match(liquidSection, /#baRpEntries\s*\{[^}]*grid-auto-rows:\s*max-content/);
assert.match(liquidSection, /#baRpEntries\s*\{[^}]*align-content:\s*start/);
assert.match(liquidSection, /#bloraAgentPage #baComposer\s*\{[^}]*grid-template-columns/);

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

// Brand icon: ICO.jpg everywhere + assistant message avatars use the brand image
const icoBytes = fs.readFileSync(path.join(root, 'ICO.jpg'));
const brandBytes = fs.readFileSync(path.join(root, 'web/brand/avatar.jpg'));
assert.ok(icoBytes.equals(brandBytes), 'web/brand/avatar.jpg matches root ICO.jpg');
assert.ok(html.includes('<link rel="icon" href="/brand/avatar.jpg" type="image/jpeg" />'));
assert.ok(html.includes('<link rel="apple-touch-icon" href="/brand/avatar.jpg" />'));
assert.match(css, /#bloraAgentPage #baThread \.ba-bubble--assistant::before\s*\{[^}]*url\("\/brand\/avatar\.jpg"\)/);
assert.doesNotMatch(css, /#baThread \.ba-bubble--assistant::before\s*\{[^}]*data:image\/svg\+xml/);

console.log('PASS: BloraDesign3 liquid header, composer and file panel chrome checks');
