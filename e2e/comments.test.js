'use strict';
// Run with PLAYWRIGHT_MODULE=/path/to/playwright node --test e2e/comments.test.js
// (Install the Playwright Chromium browser first.) Serves production assets and synthetic API data.
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const fs = require('node:fs/promises');
const path = require('node:path');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');

const video = 'aaaaaaaaaaa';
const start = "My Q1 battery is shot. The    12-oz headset has scratched lenses and stick-drift.\n";
const text = start + 'I still use it for Virtual Desktop. '.repeat(9) + 'That is all.';
const preview = text.slice(0, 250).trimEnd() + '…';
const comments = [
  { id: 'long', author: 'Fixture author', published_text: '2 days ago', text, likes: 1 },
  { id: 'zero', text: 'Short comment with no likes.', likes: 0 },
  { id: 'two', text: 'Short comment with two likes.', likes: 2 },
];
const routes = {
  '/api/session': { ok: true },
  '/api/settings': {},
  '/api/organization': { tab_groups: {} },
  '/api/feeds': [],
  '/api/library': [{ id: video + '.360', video_id: video, title: 'Fixture video', status: 'complete' }],
  ['/api/watch/' + video]: { playback: { ready: true, url: '/media/fixture.mp4' } },
  ['/api/video/' + video]: { meta: { title: 'Fixture video' }, comments: { comments } },
};

async function serve(req, res) {
  const url = new URL(req.url, 'http://localhost');
  if (url.pathname.startsWith('/api/')) {
    res.writeHead(200, { 'content-type': 'application/json' });
    return res.end(JSON.stringify(routes[url.pathname] || {}));
  }
  const shared = { 'desktop.css': 'style.css', 'comments.js': 'comments.js', 'lib.js': 'lib.js', 'hls.min.js': 'hls.min.js' };
  const file = url.pathname.startsWith('/app/')
    ? shared[url.pathname.slice(5)] || 'pwa/' + (url.pathname.slice(5) || 'index.html')
    : url.pathname.startsWith('/ui/') && url.pathname.slice(4);
  if (!file || file.split('/').includes('..')) return res.writeHead(404).end();
  try {
    const data = await fs.readFile(path.join(__dirname, '../ui', file));
    const types = { '.js': 'text/javascript', '.html': 'text/html', '.css': 'text/css' };
    res.writeHead(200, { 'content-type': types[path.extname(file)] || 'application/octet-stream' });
    res.end(data);
  } catch { res.writeHead(404).end(); }
}

for (const client of ['desktop', 'PWA']) {
  test(`${client} shows one comment body per state and pluralizes likes`, { timeout: 25000 }, async (t) => {
    const server = http.createServer(serve);
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    t.after(() => new Promise(resolve => server.close(resolve)));
    const base = `http://127.0.0.1:${server.address().port}`;
    const browser = await chromium.launch();
    try {
      const page = await browser.newPage({ serviceWorkers: 'block' });
      await page.goto(base + (client === 'desktop' ? '/ui/index.html?mock=1&active=5&watch=file' : '/app/'));
      if (client === 'PWA') {
        await page.route('**/api/watch/' + video, route => route.fulfill({ json: {
          ...routes['/api/watch/' + video], comments_loading: route.request().method() === 'POST',
        } }));
        const polled = page.waitForRequest(request => request.url().endsWith('/api/watch/' + video) && request.method() === 'GET');
        await page.getByRole('button', { name: 'Play from server', exact: true }).click({ timeout: 8000 });
        await polled;
      }
      const article = page.locator('article.comment').filter({ hasText: 'Fixture author' });
      await article.waitFor({ timeout: 8000 });
      const button = article.getByRole('button', { name: 'Show more', exact: true });
      const body = article.locator('.comment-text');
      const singleBody = async expected => {
        assert.equal(await body.count(), 1);
        assert.equal(await body.textContent(), expected);
        const rendered = await article.innerText();
        assert.equal(rendered.split('My Q1 battery is shot.').length - 1, 1);
        assert.ok(rendered.includes('The 12-oz') && rendered.includes('stick-drift.\nI still use'));
        assert.equal(await article.locator('details, summary').count(), 0);
      };
      await singleBody(preview);
      assert.equal(await button.getAttribute('aria-expanded'), 'false');
      assert.deepEqual(await page.locator('.comment-foot').allTextContents(), ['1 like', '0 likes', '2 likes']);
      await button.focus();
      await button.press('Enter');
      const collapse = article.getByRole('button', { name: 'Show less', exact: true });
      await singleBody(text);
      assert.equal(await collapse.getAttribute('aria-expanded'), 'true');
      assert.equal(await collapse.evaluate(el => el === document.activeElement), true);
      await collapse.click();
      await singleBody(preview);
      assert.equal(await button.getAttribute('aria-expanded'), 'false');
    } finally { await browser.close(); }
  });
}
