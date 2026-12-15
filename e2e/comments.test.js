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
  ['/api/watch/' + video]: { video_id: video, comments_loading: false, comments_failed: false, playback: { ready: true, url: '/media/fixture.mp4' } },
  ['/api/video/' + video]: { video_id: video, meta: { title: 'Fixture video' }, comments: { comments } },
};

async function serve(req, res, fixture) {
  const url = new URL(req.url, 'http://localhost');
  if (url.pathname.startsWith('/api/')) {
    const result = fixture?.(url, req);
    const body = result?.body || routes[url.pathname] || {};
    const projected = req.headers['x-muninn-client'] === 'pwa' && body.comments?.comments
      ? { ...body, comments: { comments: body.comments.comments.map(({ id, ...row }) => row) } }
      : body;
    res.writeHead(result?.status || 200, { 'content-type': 'application/json' });
    return res.end(JSON.stringify(projected));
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

for (const client of ['desktop', 'PWA']) {
  test(`${client} retries the initial comment read and retains comments after terminal refresh failure`, { timeout: 25000 }, async t => {
    const detailPath = '/api/video/' + video;
    let detailReads = 0, refreshes = 0, terminal = false;
    const server = http.createServer((req, res) => serve(req, res, (url, request) => {
      if (url.pathname === detailPath && request.method === 'GET') {
        if (++detailReads === 1 || terminal && client === 'PWA') {
          return { status: 503, body: { error: 'private upstream error' } };
        }
      }
      if (url.pathname === detailPath + '/comments/more' && request.method === 'POST' && url.searchParams.get('refresh') === '1') {
        refreshes++;
        if (terminal || refreshes === 1) return { status: 503, body: { error: 'private upstream error' } };
        return { body: { ok: true, stored: comments.length, has_more: false } };
      }
    }));
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    t.after(() => new Promise(resolve => server.close(resolve)));
    const browser = await chromium.launch();
    try {
      const page = await browser.newPage({ serviceWorkers: 'block' });
      await page.goto(`http://127.0.0.1:${server.address().port}` + (client === 'desktop' ? '/ui/index.html?mock=1&active=5&watch=file' : '/app/'));
      if (client === 'PWA') await page.getByRole('button', { name: 'Play from server', exact: true }).click();
      const article = page.locator('article.comment').filter({ hasText: 'Fixture author' });
      await article.waitFor({ timeout: 8000 });
      assert.ok(detailReads >= 2);
      if (client === 'desktop') {
        // Unlike the read-only PWA, desktop can ask the backend to fetch a fresh page upstream.
        await page.getByRole('button', { name: 'Refresh comments', exact: true }).click();
        await page.getByText('Comments refreshed.', { exact: true }).waitFor();
        assert.equal(refreshes, 2);
      }
      terminal = true;
      const before = client === 'desktop' ? refreshes : detailReads;
      await page.getByRole('button', { name: 'Refresh comments', exact: true }).click();
      await page.getByRole('button', { name: 'Retry comments', exact: true }).waitFor();
      assert.equal((client === 'desktop' ? refreshes : detailReads) - before, 3);
      assert.equal(await article.locator('.comment-text').textContent(), preview);
      assert.equal(await page.getByText('Comments could not load.', { exact: true }).isVisible(), true);
      assert.equal(await page.getByText('private upstream error', { exact: true }).count(), 0);
      terminal = false;
      await page.route('**/api/video/' + video, route => route.fulfill({ json: { ...routes[detailPath], comments: { comments: [{ ...comments[0], text: 'Recovered comment after retry.' }] } } }));
      await page.getByRole('button', { name: 'Retry comments', exact: true }).press('Enter');
      await page.getByRole('button', { name: 'Retry comments', exact: true }).waitFor({ state: 'hidden' });
      await article.getByText('Recovered comment after retry.', { exact: true }).waitFor();
    } finally { await browser.close(); }
  });
}


test('PWA retries a failed background fetch without reopening playback', { timeout: 25000 }, async t => {
  let retries = 0, opens = 0, recovered = false, malformed = false;
  const watch = '/api/watch/' + video;
  const server = http.createServer((req, res) => serve(req, res, (url, request) => {
    if (url.pathname === watch) {
      if (request.method === 'POST') opens++;
      return { body: { ...routes[watch], comments_failed: request.method === 'POST', comments_cached: recovered } };
    }
    if (url.pathname === '/api/video/' + video) return { body: {
      ...routes[url.pathname], comments_fresh: recovered, comments: { comments: malformed ? [{}] : recovered ? comments : [comments[0]] },
    } };
  }));
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => server.close(resolve)));
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ serviceWorkers: 'block' });
    await page.route('**' + watch + '/comments/retry', async route => {
      assert.equal(route.request().method(), 'POST');
      retries++;
      if (retries === 1) return route.fulfill({ status: 409, json: { error: 'Cooldown' } });
      // Model admission with no usable response, without TCP-level retransmission by Chromium.
      recovered = true;
      return route.abort('failed');
    });
    await page.goto(`http://127.0.0.1:${server.address().port}/app/`);
    await page.getByRole('button', { name: 'Play from server', exact: true }).click();
    const retry = page.getByRole('button', { name: 'Retry comments', exact: true });
    await retry.waitFor();
    await page.context().setOffline(true);
    await page.getByRole('button', { name: 'Refresh comments', exact: true }).press('Enter');
    await retry.waitFor();
    assert.equal(retries, 0);
    await page.context().setOffline(false);
    malformed = true;
    await page.getByRole('button', { name: 'Refresh comments', exact: true }).click();
    await retry.waitFor();
    const article = page.locator('article.comment').filter({ hasText: 'Fixture author' });
    await article.waitFor();
    malformed = false;
    await retry.click();
    await retry.waitFor();
    assert.equal(retries, 0, 'malformed detail makes Retry read-only');
    await retry.press('Enter');
    await retry.waitFor();
    assert.equal(retries, 1);
    await retry.press('Enter');
    await page.getByRole('button', { name: 'Retry comments', exact: true }).waitFor({ state: 'hidden' });
    await page.getByText('Short comment with no likes.', { exact: true }).waitFor();
    assert.equal(retries, 2);
    assert.equal(opens, 1);
  } finally { await browser.close(); }
});

test('PWA keeps stale comments readable after an explicit server-offline denial', { timeout: 25000 }, async t => {
  const watch = '/api/watch/' + video;
  let retries = 0, online = false;
  const server = http.createServer((req, res) => serve(req, res, url => {
    if (url.pathname === watch) return { body: {
      ...routes[watch], comments_failed: true, comments_cached: false,
      ...(online ? { comments_server_offline: false } : {}),
    } };
    if (url.pathname === watch + '/comments/retry') {
      retries++;
      return { status: 409, body: { reason: 'server_offline' } };
    }
    if (url.pathname === '/api/video/' + video) return { body: {
      ...routes[url.pathname], comments_fresh: false,
    } };
  }));
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => server.close(resolve)));
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ serviceWorkers: 'block' });
    await page.goto(`http://127.0.0.1:${server.address().port}/app/`);
    await page.getByRole('button', { name: 'Play from server', exact: true }).click();
    const retry = page.getByRole('button', { name: 'Retry comments', exact: true });
    const refresh = page.getByRole('button', { name: 'Refresh comments', exact: true });
    const offline = page.getByText('The server is offline.', { exact: true });
    await retry.click();
    await offline.waitFor();
    await retry.waitFor({ state: 'hidden' });
    await refresh.click();
    await offline.waitFor();
    await retry.waitFor({ state: 'hidden' });
    await page.locator('article.comment').filter({ hasText: 'Fixture author' }).waitFor();
    assert.equal(retries, 1);
    online = true;
    await refresh.click();
    await retry.waitFor();
    assert.equal(retries, 1, 'read-only refresh did not send a retry POST');
  } finally { await browser.close(); }
});

test('PWA shows the empty cache for TikTok without offering background Retry', { timeout: 25000 }, async t => {
  const id = 'tt_7668090902816017671';
  let retryPosts = 0;
  const server = http.createServer((req, res) => serve(req, res, (url, request) => {
    if (url.pathname === '/api/library') return { body: [{ ...routes['/api/library'][0], id: id + '.360', video_id: id }] };
    if (url.pathname === '/api/watch/' + id) return { body: { ...routes['/api/watch/' + video], video_id: id, comments_cached: false } };
    if (url.pathname === '/api/video/' + id) return { body: { video_id: id, comments_fresh: false, comments: { comments: [] } } };
    if (url.pathname.endsWith('/comments/retry') && request.method === 'POST') retryPosts++;
  }));
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => server.close(resolve)));
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ serviceWorkers: 'block' });
    await page.goto(`http://127.0.0.1:${server.address().port}/app/`);
    await page.getByRole('button', { name: 'Play from server', exact: true }).click();
    await page.getByText('No comments cached for this video.', { exact: true }).waitFor();
    assert.equal(await page.getByRole('button', { name: 'Retry comments', exact: true }).count(), 0);
    assert.equal(retryPosts, 0);
  } finally { await browser.close(); }
});
