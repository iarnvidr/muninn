'use strict';
// Chromium uses the real Watch UI and a locally generated, fast-start MP4.
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');

const videoId = 'aaaaaaaaaaa';
const mediaPath = '/media/' + videoId + '.360';
const ui = path.join(__dirname, '..', 'ui');
const types = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html' };

for (const completeFirst of [false, true]) {
  test(`Watch recovers a seek ${completeFirst ? 'after' : 'before'} cache completion`, { timeout: 35_000 }, async () => {
    const mp4 = fs.readFileSync(process.env.SEEK_MP4_FIXTURE);
    assert.ok(mp4.length > 32_768);
    const events = [];
    const mediaRequests = [];
    let firstBody;
    let filled = false;
    let completedStatusReads = 0;
    const server = http.createServer(async (req, res) => {
      const { pathname } = new URL(req.url, 'http://localhost');
      if (pathname === mediaPath) {
        const range = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range || '');
        if (filled && range) {
          const start = Number(range[1]);
          const end = range[2] ? Math.min(Number(range[2]), mp4.length - 1) : mp4.length - 1;
          if (start > end) { res.writeHead(416, { 'Content-Range': `bytes */${mp4.length}` }).end(); return; }
          mediaRequests.push(206);
          res.writeHead(206, { 'Content-Type': 'video/mp4', 'Accept-Ranges': 'bytes',
            'Content-Range': `bytes ${start}-${end}/${mp4.length}`, 'Content-Length': end - start + 1 });
          res.end(mp4.subarray(start, end + 1));
        } else {
          mediaRequests.push(200);
          res.writeHead(200, { 'Content-Type': 'video/mp4', 'Cache-Control': 'no-store', 'Content-Length': mp4.length,
            'Accept-Ranges': filled ? 'bytes' : 'none' });
          res.flushHeaders();
          if (filled) res.end(mp4);
          else if (!firstBody) firstBody = res;
          else res.end();
        }
        return;
      }
      if (pathname.startsWith('/ui/')) {
        const asset = path.join(ui, pathname.slice(4));
        try {
          let source = fs.readFileSync(asset);
          if (pathname === '/ui/mock.js') {
            // Hold a growing file attachment until this HTTP server marks its cache complete.
            source = source.toString().replace('statusFor(m[1])', 'await fixtureStatus(m[1])')
              .replace('window.fetch = function (input, init)', `async function fixtureStatus(id) {
                const status = statusFor(id);
                if (status.playback.ready && !(await realFetch('/fixture/filled').then(r => r.json()))) {
                  Object.assign(status.playback, { state: 'streaming', progress: 0.1, duration_seconds: 45 });
                }
                return status;
              }
              window.fetch = async function (input, init)`);
          }
          res.writeHead(200, { 'Content-Type': types[path.extname(asset)] || 'application/octet-stream' }).end(source);
        }
        catch (_) { res.end(); }
        return;
      }
      if (pathname === '/fixture/filled' && filled) completedStatusReads++;
      const body = pathname === '/fixture/filled' ? filled : pathname === '/api/video/' + videoId
        ? { meta: { title: 'Seek fixture', duration_seconds: 45 }, entries: [] } : {};
      if (pathname === '/api/logs' && req.method === 'POST') {
        let input = '';
        for await (const chunk of req) input += chunk;
        const record = JSON.parse(input);
        if (record.event === 'ui.playback.seek') events.push(JSON.parse(record.message));
      }
      res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(body));
    });
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    async function expectCompletedStatus() {
      const deadline = Date.now() + 5000;
      while (completedStatusReads === 0 && Date.now() < deadline) {
        await new Promise(resolve => setTimeout(resolve, 25));
      }
      assert.ok(completedStatusReads > 0, 'Watch must poll completed status before the scrub');
      // Drain fetch microtasks in the browser so Watch can apply the response.
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    let browser;
    try {
      browser = await chromium.launch();
      const page = await browser.newPage();
      const base = `http://127.0.0.1:${server.address().port}`;
      await page.goto(base + '/ui/index.html?mock=1&active=5&watch=file#token=test', { waitUntil: 'domcontentloaded' });
      const media = page.locator('.pv-video');
      const notice = page.locator('.pn-notice');
      await media.evaluate(el => el.muted = true);
      await page.waitForFunction(() => document.querySelector('.pv-video')?.currentSrc);
      assert.equal(await media.evaluate(el => el.readyState), 0);
      while (!firstBody) await new Promise(resolve => setTimeout(resolve, 10));
      assert.equal(mediaRequests[0], 200);
      if (!completeFirst) {
        await page.keyboard.press('l');
        await notice.filter({ hasText: 'Will seek to 0:10' }).waitFor();
        assert.equal(await media.evaluate(el => el.currentTime), 0);
      }
      // Supply metadata and some frames, not the requested part of the linear body.
      firstBody.write(mp4.subarray(0, 32_768));
      await page.waitForFunction(() => document.querySelector('.pv-video').readyState >= 1);
      await page.getByRole('button', { name: 'Pause', exact: true }).click();
      if (completeFirst) {
        filled = true;
        await expectCompletedStatus();
        assert.deepEqual(mediaRequests, [200], 'observing cache completion alone must not replace the attachment');
      }
      // In the pending-first case, the scrub supersedes the keyboard seek.
      await page.locator('.pc-seek-input').evaluate(el => {
        el.value = '32';
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      });
      if (!completeFirst) {
        await notice.filter({ hasText: 'Will seek to 0:32' }).waitFor();
        assert.ok(await media.evaluate(el => el.currentTime < 10));
        filled = true;
      }
      // Leave the original 200 response incomplete. The new attachment must get a 206.
      await page.waitForFunction(() => {
        const el = document.querySelector('.pv-video');
        return !el.seeking && Math.abs(el.currentTime - 32) < 0.1;
      });
      assert.equal(await media.evaluate(el => el.paused), true);
      await page.locator('.player').focus();
      await page.keyboard.press('ArrowLeft');
      await page.waitForFunction(() => Math.abs(document.querySelector('.pv-video').currentTime - 27) < 0.1);
      assert.ok(mediaRequests.includes(206), 'media element must fetch the completed file with Range');
      const deadline = Date.now() + 3000;
      while (!events.some(e => e.seek_target === 27 && e.seek_outcome === 'applied') && Date.now() < deadline) {
        await new Promise(resolve => setTimeout(resolve, 25));
      }
      if (!completeFirst) {
        assert.ok(events.some(e => e.seek_target === 10 && e.seek_outcome === 'queued' && e.reason === 'metadata_not_ready'));
        assert.ok(events.some(e => e.seek_target === 10 && e.seek_outcome === 'ignored' && e.reason === 'superseded'));
      }
      const issued = events.find(e => e.seek_target === 32 && e.seek_outcome === 'issued');
      assert.ok(issued);
      assert.ok(events.some(e => e.seek_id === issued.seek_id && e.seek_outcome === 'applied' && e.source_instance !== issued.source_instance));
      assert.ok(events.some(e => e.seek_target === 27 && e.seek_outcome === 'applied'));
      await page.keyboard.press('End');
      await page.waitForFunction(() => {
        const el = document.querySelector('.pv-video');
        return !el.seeking && Math.abs(el.currentTime - el.duration) < 0.1;
      });
    } catch (error) {
      console.error('Seek fixture state:', JSON.stringify({ events, mediaRequests }));
      throw error;
    } finally {
      firstBody?.destroy();
      await browser?.close();
      server.close();
    }
  });
}
