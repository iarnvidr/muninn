'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const fs = require('node:fs/promises');
const path = require('node:path');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const ui = path.join(__dirname, '../ui');
const types = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html' };

test('vertical watch tabs: plain titles, keyboard close, persisted width and color-only states', { timeout: 30000 }, async t => {
  const server = http.createServer(async (req, res) => {
    const { pathname } = new URL(req.url, 'http://localhost');
    if (pathname.startsWith('/api/')) {
      return res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(
        pathname === '/api/settings' ? { tab_layout: 'vertical' } : pathname === '/api/library' ? [] : pathname === '/api/organization' ? { tab_groups: {} } : {}));
    }
    if (!pathname.startsWith('/ui/')) return res.writeHead(404).end();
    try {
      const data = await fs.readFile(path.join(ui, pathname.slice(4)));
      res.writeHead(200, { 'Content-Type': types[path.extname(pathname)] || 'application/octet-stream' }).end(data);
    } catch { res.writeHead(404).end(); }
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => server.close(resolve)));
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
    const url = `http://127.0.0.1:${server.address().port}/ui/index.html?mock=1&active=5&watch=none`;
    await page.goto(url);
    const handle = page.getByRole('separator', { name: 'Resize tabs' });
    await handle.waitFor();
    await page.waitForSelector('#tabstrip .tab[data-id="5"]');
    const width = selector => page.locator(selector).evaluate(el => el.offsetWidth);
    const original = await width('.tabrow'), navigation = await width('#sidebar');
    const drag = async delta => {
      const box = await handle.boundingBox();
      await page.mouse.move(box.x + box.width / 2, box.y + 100);
      await page.mouse.down();
      await page.mouse.move(box.x + box.width / 2 + delta, box.y + 100, { steps: 4 });
      await page.mouse.up();
    };
    await drag(83);
    assert.equal(await width('.tabrow'), original + 83);
    assert.equal(await width('#sidebar'), navigation);
    await page.reload();
    await handle.waitFor();
    assert.equal(await width('.tabrow'), original + 83);
    await drag(600);
    assert.equal(await width('.tabrow'), 480);
    await page.setViewportSize({ width: 720, height: 600 });
    await page.waitForFunction(() => document.querySelector('.tabrow').offsetWidth <= 720 - document.querySelector('#sidebar').offsetWidth - 200);
    await page.setViewportSize({ width: 1200, height: 800 });
    await page.waitForFunction(() => document.querySelector('.tabrow').offsetWidth === 480);
    await drag(-550);
    assert.equal(await width('.tabrow'), 144);
    await handle.dblclick();
    assert.equal(await width('.tabrow'), original);
    await page.reload();
    await handle.waitFor();
    assert.equal(await width('.tabrow'), original);
    await page.waitForSelector('#tabstrip .tab[data-id="5"]');
    await page.getByRole('button', { name: 'Settings', exact: true }).click();
    const indicator = page.getByLabel('Tab state indicator', { exact: true });
    await indicator.waitFor();
    await page.evaluate(() => {
      // Supply independent native/cache states; use the production render and settings controls.
      const M = window.Muninn;
      M.watch.playingTab = () => 4;
      const ipc = window.__TAURI_INTERNALS__;
      const invoke = ipc.invoke.bind(ipc);
      ipc.invoke = async (command, args) => {
        if (command === 'tab_close' && [6, 7].includes(args.successor)) {
          args = { ...args, successor: window.__fixtureTabIds[args.successor - 6] };
        }
        const result = await invoke(command, args);
        if (command !== 'tabs_state') return result;
        const ids = window.__fixtureTabIds || [];
        const display = id => ids.includes(id) ? ids.indexOf(id) + 6 : id;
        return { ...result, active: display(result.active), rev: result.rev + 100, tabs: result.tabs.map(raw => ({ ...raw, id: display(raw.id) })).map(row => ({ ...row,
          state: row.id === 6 ? 'sleeping' : row.id === 7 ? 'restoring' : 'live',
          face: row.id <= 5 ? 'watch' : 'yt',
          title: `Fixture full video title ${row.id} with a long ending`,
          channel: row.id % 2 === 0 ? 'Fixture channel' : '', video_id: row.id <= 5 ? 'aaaaaaaaaaa' : null,
          media_cache: { state: ['cached', 'missing', 'downloading', 'cached', 'failed'][row.id - 1], progress_percent: 36 },
        })) };
      };
      return Promise.all([6,7].map(id => ipc.invoke('tab_new', { url: 'https://fixture.invalid/' + id }))).then(ids => {
        window.__fixtureTabIds = ids;
        return ipc.invoke('tab_activate', { id: 5 });
      }).then(() => M.refreshTabs());
    });
    const rows = page.locator('#tabstrip .tab');
    assert.deepEqual(await rows.evaluateAll(els => els.map(el => [el.dataset.id, el.dataset.tabState, el.title])),
      ['ready', 'missing', 'downloading', 'playing', 'failed', 'unknown', 'unknown'].map((state, i) => [String(i + 1), state,
        `Fixture full video title ${i + 1} with a long ending` + (i % 2 ? ' — Fixture channel' : '')]));
    assert.equal(await indicator.inputValue(), 'icons');
    assert.equal(await rows.locator('.tab-lead svg,.tab-lead .spinner').count(), 7);
    await indicator.selectOption({ label: 'Color only' });
    assert.equal(await rows.locator('.tab-lead svg,.tab-lead .spinner').count(), 0);
    const styles = await rows.evaluateAll(els => els.map(el => {
      const css = getComputedStyle(el);
      return [css.backgroundImage, css.backgroundColor, css.boxShadow];
    }));
    assert.equal(new Set(styles.map(row => row[0])).size, 6);
    assert.ok(styles.every(row => /linear-gradient\(/.test(row[0]) && row[0].includes('55%')));
    assert.notEqual(styles[4][1], styles[0][1]);
    assert.notEqual(styles[4][2], 'none');
    const row = page.locator('#tabstrip .tab[data-id="5"]');
    assert.equal(await row.locator('.tab-title').evaluate(el => el.scrollWidth > el.clientWidth), true);
    const close = row.getByRole('button', { name: /^Close / });
    const titleWidth = () => row.locator('.tab-title').evaluate(el => el.offsetWidth);
    await page.mouse.move(1100, 750);
    assert.equal(await close.evaluate(el => getComputedStyle(el).opacity), '0');
    assert.equal(await row.locator('.tab-title').textContent(), 'Fixture full video title 5 with a long ending');
    const idle = await titleWidth();
    await row.hover();
    assert.equal(await close.evaluate(el => getComputedStyle(el).opacity), '1');
    assert.ok(await titleWidth() < idle);
    await page.mouse.move(1100, 750);
    await page.evaluate(() => {
      const M = window.Muninn;
      M.organization.tab_order = ['1', '2', '3', '5', '7', '6'];
      M.organization.tab_groups = { Hidden: { tab_ids: ['4'], collapsed: true } };
      M.refreshTabAppearance();
    });
    await row.getByRole('tab').focus();
    await page.keyboard.press('Tab');
    assert.equal(await close.evaluate(el => el === document.activeElement && getComputedStyle(el).opacity === '1'), true);
    await page.keyboard.press('Enter');
    await page.locator('#tabstrip [data-id="5"]').waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement?.closest('.tab')?.dataset.id === '7' && document.activeElement.getAttribute('aria-selected') === 'true');
    // Invoke the chrome entry point used by File → Close Tab (not a native key event).
    await page.evaluate(() => window.muninnCloseActiveTab(window.Muninn.tabs.active));
    await page.locator('#tabstrip [data-id="7"]').waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement?.closest('.tab')?.dataset.id === '6' && document.activeElement.getAttribute('aria-selected') === 'true');
  } finally { await browser.close(); }
});
