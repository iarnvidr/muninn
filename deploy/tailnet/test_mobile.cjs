// Run with Node and Playwright installed against a test instance on the tailnet.
// MUNINN_TEST_URL=https://YOUR-HOST:PORT/ui/ node test_mobile.cjs
const assert = require('node:assert/strict');
const { chromium, webkit } = require('playwright');

async function check(engine, url) {
  const browser = await engine.launch();
  try {
    const page = await browser.newPage({
      viewport: { width: 320, height: 650 }, hasTouch: true, isMobile: true
    });
    const errors = [];
    page.setDefaultTimeout(10000);
    page.on('pageerror', e => errors.push(e.message));
    page.on('request', req => {
      const target = new URL(req.url());
      if (/^https?:$/.test(target.protocol) && target.origin !== url.origin)
        errors.push('Unexpected request to ' + target.host);
    });
    await page.goto(url.href, { waitUntil: 'domcontentloaded' });
    const nav = page.locator('.touch-nav');
    await nav.waitFor();
    await page.waitForFunction(() => Number(document.querySelector('.touch-count')?.textContent) > 0);
    const tap = label => nav.getByRole('button', { name: label, exact: true }).tap();
    const fits = async () => assert.ok(await page.evaluate(() =>
      document.documentElement.scrollWidth <= innerWidth &&
      document.querySelector('.touch-nav').getBoundingClientRect().bottom <= innerHeight + 1
    ));
    const current = name => nav.locator('[aria-current][aria-label="' + name + '"]').waitFor();
    await tap('Browse');
    await current('Browse');
    await fits();
    await tap('Library');
    await current('Library');
    await fits();
    await tap('More');
    await page.locator('.touch-sheet-body [aria-label="Feeds"]').tap();
    await current('More');
    await page.locator('.feed-kind-filters').waitFor();
    await fits();
    await page.goBack();
    await current('Library');
    await page.locator('.touch-header [aria-label^="Open tabs"]').tap();
    await page.locator('.touch-tab').first().waitFor();
    await page.locator('.touch-sheet [aria-label="Dismiss"]').tap();
    await page.locator('.touch-header [aria-label="Search Muninn"]').tap();
    await page.locator('.touch-filters').tap();
    await page.locator('.search-filters').waitFor();
    await fits();
    await page.setViewportSize({ width: 844, height: 390 });
    await nav.waitFor();
    await fits();
    await tap('More');
    await page.locator('.touch-sheet-body [aria-label="Rules"]').tap();
    await current('More');
    await fits();
    await page.setViewportSize({ width: 1280, height: 800 });
    await nav.waitFor({ state: 'hidden' });
    await page.locator('#side-nav').waitFor();
    assert.deepEqual(errors, []);
    console.log(engine.name(), 'mobile navigation passed');
  } finally {
    await browser.close();
  }
}

(async () => {
  const url = new URL(process.env.MUNINN_TEST_URL);
  for (const engine of [chromium, webkit]) await check(engine, url);
})().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
