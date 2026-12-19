'use strict';
// Run with the isolated --server fixture from verify-blora-correction-browser.js.
const assert = require('node:assert/strict');
const { chromium } = require('playwright');
const base = process.env.BLORA_TEST_URL || 'http://127.0.0.1:18581';

async function main() {
  const browser = await chromium.launch({ executablePath: process.env.CHROME_BIN || '/usr/bin/google-chrome-stable', args: ['--no-sandbox'] });
  try {
    const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
    let releaseProviders;
    const providersReady = new Promise(resolve => { releaseProviders = resolve; });
    await page.route('**/*', async route => {
      const url = new URL(route.request().url());
      if (url.origin !== new URL(base).origin) return route.abort();
      if (url.pathname === '/api/user/my-providers') await providersReady;
      return route.continue();
    });
    async function go(hash, selector) {
      await page.goto(base + '/console' + hash, { waitUntil: 'domcontentloaded' });
      await page.locator(selector).first().waitFor({ timeout: 20000 });
    }
    await go('#myUpstream', '#myUpstreamPage.active #myProvidersTable [data-loading]');
    const loading = page.locator('#myProvidersTable .blora-table-loading');
    assert.equal(await loading.evaluate(el => getComputedStyle(el).backgroundColor), 'rgba(0, 0, 0, 0)');
    assert.match(await loading.evaluate(el => getComputedStyle(el.parentElement).backgroundColor), /\/ 0\.[0-9]+\)/, 'loading shell is translucent');
    releaseProviders();

    await go('#modelLibrary', '#modelLibraryPage.active #libraryQuickAddSystemProvider');
    const quickAdd = page.locator('#modelLibraryPage .model-library-header .model-library-header-left > button#libraryQuickAddSystemProvider');
    assert.equal(await quickAdd.count(), 1);
    assert.match(await quickAdd.evaluate(el => getComputedStyle(el).borderRadius), /999px/);
    await quickAdd.click();
    await page.locator('#quickAddProviderText').waitFor();
    await page.keyboard.press('Escape');
    const rights = await page.evaluate(() => {
      app.user.isAdmin = false;
      app.checkAdminStatus();
      const hiddenForMember = document.getElementById('libraryQuickAddSystemProvider').hidden;
      app.user.isAdmin = true;
      app.checkAdminStatus();
      return hiddenForMember;
    });
    assert.ok(rights);
    for (const width of [390, 1440]) {
      await page.setViewportSize({ width, height: 900 });
      assert.ok(await quickAdd.isVisible());
      assert.ok(await quickAdd.evaluate(el => {
        const a = el.getBoundingClientRect(), b = el.closest('.model-library-header').getBoundingClientRect();
        return a.left >= b.left && a.right <= b.right;
      }));
    }

    await go('#sessions', '#sessionsPage.active .ml-filter-sort');
    const sort = page.locator('#sessionsPage .ml-filter-sort');
    await sort.locator('[part="trigger"]').waitFor();
    await sort.evaluate(el => {
      const trigger = el.shadowRoot.querySelector('[part="trigger"]');
      trigger.focus();
    });
    const readTrigger = locator => locator.evaluate(el => {
      const t = el.shadowRoot.querySelector('[part="trigger"]');
      const style = getComputedStyle(t);
      return { radius: style.borderRadius, corner: style.cornerShape, outline: style.outlineStyle, ring: style.boxShadow, focused: t.matches(':focus-visible') };
    });
    const idle = await readTrigger(sort);
    assert.equal(idle.radius, '999px');
    if (idle.corner) assert.match(idle.corner, /^(round|superellipse\(1\))$/);
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('#sessionsPage .ml-filter-sort').shadowRoot.querySelector('[part="popup"]')?.matches(':popover-open'));
    await page.keyboard.press('Escape');
    const focused = await readTrigger(sort);
    assert.equal(focused.outline, 'none');
    assert.ok(focused.focused);
    assert.match(focused.ring, /inset/);
    assert.ok(!focused.ring.includes(','), `only one focus edge: ${focused.ring}`);

    await go('#bloraAgent/chat', '#baSessionBar');
    assert.ok(await page.locator('#baSessionBar #baContextBtn').isVisible(), 'session bar exposes context selector');
    assert.ok(await page.locator('#baSessionBar #baModelPicker').isVisible(), 'session bar exposes model selector');
    await page.locator('#baSessionBar #baContextBtn').click();
    await page.waitForFunction(() => !document.getElementById('baContextPanel').hidden);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.getElementById('baContextPanel').hidden);
    await page.goto(base + '/admin#adminProviders', { waitUntil: 'domcontentloaded' });
    const adminSelect = page.locator('#adminProvidersPage.active #providerKeyModeFilter');
    await adminSelect.locator('[part="trigger"]').waitFor();
    assert.equal((await readTrigger(adminSelect)).radius, '999px');
    await adminSelect.locator('[part="trigger"]').click();
    assert.equal((await readTrigger(adminSelect)).outline, 'none');
    assert.equal((await readTrigger(adminSelect)).radius, '999px');
    await page.keyboard.press('Escape');
    console.log('PASS upstream loading, console/admin capsule selects, Agent session bar and permitted model-library quick-add');
  } finally {
    await browser.close();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
