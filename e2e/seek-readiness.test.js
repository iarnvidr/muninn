'use strict';
// Chromium uses the real Watch UI and locally generated MP4 and fMP4 HLS media.
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');

const videoId = 'aaaaaaaaaaa';
const mediaPath = '/media/' + videoId + '.360';
const ui = path.join(__dirname, '..', 'ui');
const types = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html' };

async function until(observed, message, timeout = 5000) {
  const deadline = Date.now() + timeout;
  while (!observed() && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 25));
  assert.ok(observed(), message);
}

for (const scenario of ['pending', 'completed', 'decode', 'stall']) {
  const completeFirst = scenario === 'completed';
  const fallback = scenario === 'decode' || scenario === 'stall';
  test(`Watch recovers a seek from a partial 200 (${scenario})`, { timeout: 45_000 }, async () => {
    const mp4 = fs.readFileSync(process.env.SEEK_MP4_FIXTURE);
    assert.ok(mp4.length > 32_768);
    const events = [];
    const growingPath = mediaPath + '.growing';
    const completedRanges = [];
    const linearBodies = new Set();
    const prefix = mp4.subarray(0, 32_768);
    let releasedPrefix = false;
    let filled = false;
    let exactReads = 0;
    const failures = [], compatibilityRequests = [];
    const advertised = () => filled && !fallback;
    const server = http.createServer(async (req, res) => {
      const { pathname } = new URL(req.url, 'http://localhost');
      if (pathname === mediaPath || pathname === growingPath) {
        const complete = pathname === mediaPath && filled;
        const range = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range || '');
        if (complete && range) {
          const start = Number(range[1]);
          const end = range[2] ? Math.min(Number(range[2]), mp4.length - 1) : mp4.length - 1;
          if (start > end) { res.writeHead(416, { 'Content-Range': `bytes */${mp4.length}` }).end(); return; }
          const length = end - start + 1;
          res.once('finish', () => completedRanges.push({ start, end, length }));
          res.writeHead(206, { 'Content-Type': 'video/mp4', 'Accept-Ranges': 'bytes', 'Cache-Control': 'no-store',
            'Content-Range': `bytes ${start}-${end}/${mp4.length}`, 'Content-Length': length });
          res.end(mp4.subarray(start, end + 1));
        } else {
          res.writeHead(200, { 'Content-Type': 'video/mp4', 'Cache-Control': 'no-store', 'Content-Length': mp4.length,
            'Accept-Ranges': complete ? 'bytes' : 'none' });
          res.flushHeaders();
          if (complete) res.end(mp4);
          else {
            linearBodies.add(res);
            res.once('close', () => linearBodies.delete(res));
            // A retry before completion is still a growing response, not a
            // short body that can independently cause a transport error.
            if (releasedPrefix) res.write(prefix);
          }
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
                  Object.assign(status.playback, { state: 'streaming', progress: 0.1, duration_seconds: 45, url_path: ${JSON.stringify(growingPath)} });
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
      let body = {};
      if (pathname === '/fixture/filled') body = advertised();
      if (pathname === '/api/video/' + videoId) body = { video_id: videoId, comments: null, meta: { title: 'Seek fixture', duration_seconds: 45 }, entries: [] };
      if (pathname === '/api/entries/' + videoId + '.360') {
        exactReads++;
        body = filled ? { id: videoId + '.360', video_id: videoId, status: 'complete', ext: 'mp4', media_url: mediaPath } : null;
      }
      if (/^\/api\/entries\/[^/]+\/playback$/.test(pathname) && req.method === 'POST') compatibilityRequests.push(req.url);
      if (pathname === '/api/logs' && req.method === 'POST') {
        let input = '';
        for await (const chunk of req) input += chunk;
        const record = JSON.parse(input);
        if (record.event === 'ui.playback.seek') events.push(JSON.parse(record.message));
        if (['ui.playback.error', 'ui.playback.stall'].includes(record.event)) {
          failures.push({ event: record.event, ...JSON.parse(record.message) });
        }
      }
      res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(body));
    });
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    let browser;
    try {
      browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] });
      const page = await browser.newPage();
      const base = `http://127.0.0.1:${server.address().port}`;
      await page.goto(base + '/ui/index.html?mock=1&active=5&watch=file#token=test', { waitUntil: 'domcontentloaded' });
      const media = page.locator('.pv-video');
      const notice = page.locator('.pn-notice');
      await media.evaluate(el => {
        el.muted = true;
        window.linearVideo = el;
        window.seekFrames = [];
        document.addEventListener('seeked', ({ target, isTrusted }) => {
          if (!isTrusted || target !== Muninn.watch.video || target.seeking) return;
          window.seekFrames.push({ time: target.currentTime, paused: target.paused, linear: target === window.linearVideo });
        }, true);
      });
      await page.waitForFunction(() => document.querySelector('.pv-video')?.currentSrc);
      assert.equal(await media.evaluate(el => el.readyState), 0);
      await until(() => linearBodies.size > 0, 'the linear response must be open');
      assert.equal(await media.evaluate(el => new URL(el.currentSrc).pathname), growingPath);
      assert.deepEqual(completedRanges, []);
      if (scenario === 'pending') {
        await page.keyboard.press('l');
        await notice.filter({ hasText: 'Will seek to 0:10' }).waitFor();
        assert.equal(await media.evaluate(el => el.currentTime), 0);
      }
      // Supply metadata and some frames, not the requested part of the linear body.
      releasedPrefix = true;
      for (const body of linearBodies) body.write(prefix);
      await page.waitForFunction(() => {
        const el = Muninn.watch.video;
        return el.readyState >= 2 && el.getVideoPlaybackQuality().totalVideoFrames > 0;
      });
      assert.ok(linearBodies.size > 0, 'a growing response must still be open');
      assert.ok(await media.evaluate(el => {
        if (el.ended || el.error) return false;
        const ranges = el.seekable;
        for (let i = 0; i < ranges.length; i++) {
          if (ranges.start(i) <= 32 && ranges.end(i) >= 32) return false;
        }
        return true;
      }), '32 seconds must be outside the growing file’s native seekable ranges');
      if (scenario !== 'stall') await page.getByRole('button', { name: 'Pause', exact: true }).click();
      if (completeFirst) {
        filled = true;
        await page.waitForFunction(() => Muninn.watch.state().status.playback.state === 'cached');
        assert.ok(await media.evaluate(el => el === window.linearVideo), 'observing cache completion alone must not replace the attachment');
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
        if (scenario === 'decode') {
          // Inject the native error classification, not a fake seek or a new
          // source. Truncated HTTP alone can surface as NETWORK rather than DECODE.
          await media.evaluate(el => {
            Object.defineProperty(el, 'error', { value: { code: 3, message: 'fixture decode fault' } });
            el.dispatchEvent(new Event('error'));
          });
        }
      }
      async function applied(position, playing = false) {
        await page.waitForFunction(({ position, playing }) => {
          const el = Muninn.watch.video;
          return el !== window.linearVideo && !el.seeking && el.readyState >= 2 && el.videoWidth > 0
            && el.getVideoPlaybackQuality().totalVideoFrames > 0
            && (playing || (el.paused && Math.abs(el.currentTime - position) < 0.08))
            && window.seekFrames.some(frame => !frame.linear && frame.paused === !playing
              && Math.abs(frame.time - position) < 0.08);
        }, { position, playing }, { timeout: 20_000 });
        let issued;
        await until(() => {
          issued = events.find(e => e.seek_outcome === 'issued' && Math.abs(e.seek_target - position) < 0.005);
          return issued && events.some(e => e.seek_id === issued.seek_id && e.seek_outcome === 'applied'
            && Math.abs(e.time - position) < 0.08 && e.ready_state >= 2 && e.seeking === false);
        }, `applied seek at ${position}`);
        return issued;
      }
      // Leave the original 200 incomplete. For the playing stall case, use
      // the seeked event's clock; the live clock can advance before we pause.
      const issued = await applied(32, scenario === 'stall');
      if (scenario === 'stall') await page.getByRole('button', { name: 'Pause', exact: true }).click();
      await page.waitForFunction(() => Muninn.watch.video.paused);
      await page.locator('.player').focus();
      const back = await media.evaluate(el => el.currentTime - 5);
      await page.keyboard.press('ArrowLeft');
      await applied(back);
      assert.equal(await media.evaluate(el => new URL(el.currentSrc).pathname), mediaPath);
      await until(() => completedRanges.some(({ start, end, length }) => start >= 0
        && end < mp4.length && length === end - start + 1 && length > 0),
      'the replacement URL must finish serving a valid 206 byte range');
      if (scenario === 'pending') {
        assert.ok(events.some(e => e.seek_target === 10 && e.seek_outcome === 'queued' && e.reason === 'metadata_not_ready'));
        assert.ok(events.some(e => e.seek_target === 10 && e.seek_outcome === 'ignored' && e.reason === 'superseded'));
      }
      assert.ok(issued.source_instance);
      assert.ok(events.some(e => e.seek_id === issued.seek_id && e.seek_outcome === 'applied'
        && e.source_instance && e.source_instance !== issued.source_instance));
      if (fallback) {
        const event = scenario === 'decode' ? 'ui.playback.error' : 'ui.playback.stall';
        await until(() => failures.some(f => f.event === event && f.source_instance === issued.source_instance
          && (scenario !== 'stall' || (f.paused === false && f.seeking === false && f.time < 10))), 'fallback breadcrumb on the linear attachment');
        assert.equal(await page.evaluate(() => Muninn.watch.state().status.playback.state), 'streaming');
        assert.equal(exactReads, 1, 'fallback checks the exact completed copy despite stale Watch status');
        assert.deepEqual(compatibilityRequests, [], 'the completed file wins over compatibility preparation');
      }
      const end = await media.evaluate(el => el.duration);
      assert.ok(Math.abs(end - 45) < 0.005);
      await page.keyboard.press('End');
      await applied(end);
      assert.ok(Math.abs(await media.evaluate(el => el.currentTime) - end) < 0.08);
    } catch (error) {
      console.error('Seek fixture state:', JSON.stringify({ scenario, events, failures, completedRanges, exactReads, compatibilityRequests }));
      throw error;
    } finally {
      for (const body of linearBodies) body.destroy();
      await browser?.close();
      server.close();
    }
  });
}

test('retained HLS EOF reopens the longer exact file; real file EOF latches and replay rearms', { timeout: 45_000 }, async () => {
  const mp4 = fs.readFileSync(process.env.SEEK_MP4_FIXTURE);
  const hlsDir = process.env.SEEK_HLS_FIXTURE;
  const prefix = '/h/test/' + videoId + '.360/';
  const full = fs.readFileSync(path.join(hlsDir, 'index.m3u8'), 'utf8');
  const segmentLines = [...full.matchAll(/^#EXTINF:([\d.]+),.*\n[^#\n]+/gm)];
  assert.ok(segmentLines.length > 10);
  const edge = segmentLines.slice(0, 6).reduce((sum, line) => sum + Number(line[1]), 0);
  const short = full.slice(0, segmentLines[6].index).trimEnd() + '\n#EXT-X-ENDLIST\n';
  const reports = [];
  const manifests = [];
  let filled = false, exactReads = 0, fileReads = 0;
  let releaseEntry, releaseIngest, holdIngest;
  const holdEntry = new Promise(resolve => { releaseEntry = resolve; });
  const server = http.createServer(async (req, res) => {
    const { pathname } = new URL(req.url, 'http://localhost');
    if (pathname === mediaPath) {
      fileReads++;
      if (!filled) { res.writeHead(404).end(); return; }
      const range = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range || '');
      const headers = { 'Content-Type': 'video/mp4', 'Accept-Ranges': 'bytes', 'Cache-Control': 'no-store' };
      if (!range) { res.writeHead(200, { ...headers, 'Content-Length': mp4.length }).end(mp4); return; }
      const start = Number(range[1]);
      const end = range[2] ? Math.min(Number(range[2]), mp4.length - 1) : mp4.length - 1;
      if (start > end) { res.writeHead(416, { 'Content-Range': `bytes */${mp4.length}` }).end(); return; }
      res.writeHead(206, { ...headers, 'Content-Range': `bytes ${start}-${end}/${mp4.length}`,
        'Content-Length': end - start + 1 }).end(mp4.subarray(start, end + 1));
      return;
    }
    if (pathname.startsWith(prefix)) {
      const name = pathname.slice(prefix.length);
      if (name === 'index.m3u8') {
        manifests.push(filled ? 'full' : 'short');
        res.writeHead(200, { 'Content-Type': 'application/vnd.apple.mpegurl', 'Cache-Control': 'no-store' }).end(filled ? full : short);
      } else if (/^(?:init\.mp4|index\d+\.m4s)$/.test(name)) {
        res.writeHead(200, { 'Content-Type': 'video/mp4' }).end(fs.readFileSync(path.join(hlsDir, name)));
      } else res.writeHead(404).end();
      return;
    }
    if (pathname.startsWith('/ui/')) {
      const asset = path.join(ui, pathname.slice(4));
      try {
        let source = fs.readFileSync(asset);
        if (pathname === '/ui/mock.js') {
          source = source.toString().replace('statusFor(m[1])', 'await fixtureStatus(m[1])')
            // Record the real Watch command, but leave the attachment in place to test replay.
            .replace('tab_open_video(a) {', "tab_open_video(a) { if (a.playlist?.list_id === 'PL-fixture') return;")
            .replace('window.fetch = function (input, init)', `async function fixtureStatus(id) {
              const status = statusFor(id);
              if (status.playback.ready && !(await realFetch('/fixture/filled').then(r => r.json()))) {
                Object.assign(status.playback, { state: 'streaming', kind: 'hls', progress: 0.1,
                  duration_seconds: 45, url_path: ${JSON.stringify(prefix + 'index.m3u8')} });
              }
              return status;
            }
            window.fetch = async function (input, init)`);
        }
        res.writeHead(200, { 'Content-Type': types[path.extname(asset)] || 'application/octet-stream' }).end(source);
      } catch (_) { res.writeHead(404).end(); }
      return;
    }
    let body = {};
    if (pathname === '/fixture/filled') body = filled;
    if (pathname === '/api/video/' + videoId) body = { video_id: videoId, comments: null, meta: { title: 'Retained HLS fixture', duration_seconds: 45 }, entries: [] };
    if (pathname === '/api/entries/' + videoId + '.360') {
      exactReads++;
      await holdEntry;
      body = { id: videoId + '.360', video_id: videoId, status: 'complete', ext: 'mp4', media_url: mediaPath };
    }
    if (pathname === '/api/ingest/playback' && req.method === 'POST') {
      let input = '';
      for await (const chunk of req) input += chunk;
      const report = JSON.parse(input);
      reports.push(report);
      if (report.ended) await holdIngest;
    }
    res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(body));
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser, page;
  try {
    browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] });
    page = await browser.newPage();
    const base = `http://127.0.0.1:${server.address().port}`;
    const commands = (minimum = 0) => {
      const count = window.__mock.calls
        .filter(call => call.cmd === 'tab_open_video' && call.args.playlist?.list_id === 'PL-fixture').length;
      return count >= minimum ? count : false;
    };
    // Pause on the first real playing event, before Playwright has to observe
    // readiness across processes. The explicit play below owns the EOF phase.
    await page.addInitScript(() => {
      function pauseStartup({ target, isTrusted }) {
        if (!isTrusted || target !== window.Muninn?.watch?.video) return;
        document.removeEventListener('playing', pauseStartup, true);
        target.muted = true;
        target.pause();
        window.eofStartupVideo = target;
      }
      document.addEventListener('playing', pauseStartup, true);
    });
    await page.goto(base + '/ui/index.html?mock=1&active=5&watch=file&hlsjs=1#token=test', { waitUntil: 'domcontentloaded' });
    const media = page.locator('.pv-video');
    await page.waitForFunction(() => {
      const { state, video } = Muninn.watch;
      const c = state();
      return c?.resumeDone && c.engine === 'hls.js' && video.readyState >= 2
        && video === window.eofStartupVideo && video.paused && !video.ended;
    });
    const original = await media.evaluate(el => el.currentSrc);
    assert.ok(original.startsWith('blob:'));
    assert.deepEqual(manifests, ['short']);
    assert.equal(exactReads, 0, 'startup must not reach EOF');
    filled = true; // Same URL now serves a longer playlist; the element still has the old attachment.
    await page.waitForFunction(() => Muninn.watch.state().status.playback.state === 'cached');
    assert.equal(fileReads, 0);
    assert.equal(await media.evaluate(el => el.currentSrc), original);
    await page.evaluate(id => {
      const { state, video } = Muninn.watch;
      state().queue = { list_id: 'PL-fixture', index: 0, items: [{ id }, { id: 'bbbbbbbbbbb' }] };
      window.fileSeeks = [];
      window.fileStarts = [];
      const isReplacement = el => el === Muninn.watch.video && el !== video && el.currentSrc.includes('/media/');
      document.addEventListener('seeked', ({ target, isTrusted }) => {
        if (isTrusted && isReplacement(target)) window.fileSeeks.push(target.currentTime);
      }, true);
      document.addEventListener('playing', ({ target, isTrusted }) => {
        if (isTrusted && isReplacement(target)) window.fileStarts.push(window.fileSeeks.length);
      }, true);
      return video.play();
    }, videoId);
    await page.waitForFunction(() => Muninn.watch.video.ended);
    const oldEdge = await media.evaluate(el => el.currentTime);
    assert.ok(Math.abs(oldEdge - edge) < 0.15);
    await until(() => exactReads === 1, 'EOF queries the exact entry');
    assert.equal(await page.evaluate(commands), 0);
    assert.equal(reports.filter(r => r.ended).length, 0);
    assert.equal(fileReads, 0);
    releaseEntry();
    await page.waitForFunction(pos => {
      const { state, video } = Muninn.watch;
      return state().resumeDone && !video.paused && video.currentSrc.includes('/media/')
        && video.readyState >= 2 && video.getVideoPlaybackQuality().totalVideoFrames > 0
        && window.fileStarts.length && window.fileSeeks.some(time => Math.abs(time - pos) <= 0.005);
    }, oldEdge);
    assert.ok(await page.evaluate(() => window.fileStarts[0] > 0), 'file playback follows native seek confirmation');
    assert.equal(await page.evaluate(commands), 0, 'old attachment EOF must not advance the queue');
    assert.ok(fileReads > 0);
    assert.deepEqual(manifests, ['short'], 'do not use a freshly fetched playlist as proof');
    assert.equal(reports.filter(r => r.ended).length, 0);

    const finishFile = async expected => {
      holdIngest = new Promise(resolve => { releaseIngest = resolve; });
      await media.evaluate(async el => { el.currentTime = el.duration - 0.75; await el.play(); });
      await page.waitForFunction(() => Muninn.watch.video.ended && Muninn.watch.state().terminal);
      await until(() => reports.filter(r => r.ended).length === expected, `terminal ingest ${expected} reached the server`);
      await page.evaluate(() => {
        Muninn.watch.video.dispatchEvent(new Event('pause'));
        window.dispatchEvent(new Event('pagehide'));
      });
      assert.equal(await page.evaluate(commands), expected - 1, 'queue must not advance before the EOF response');
      releaseIngest();
      await page.waitForFunction(commands, expected, { timeout: 5000 });
      assert.equal(await page.evaluate(commands), expected, 'one queue command per accepted EOF');
    };
    await finishFile(1);
    const end = reports.find(r => r.ended);
    const nativeEnd = await media.evaluate(el => ({ position: el.currentTime, duration: el.duration }));
    assert.ok(Math.abs(nativeEnd.duration - 45) < 0.005);
    assert.equal(end.position_seconds, Math.floor(nativeEnd.position));
    assert.equal(end.duration_seconds, 45);
    await page.evaluate(() => {
      Muninn.watch.video.dispatchEvent(new Event('pause'));
      window.dispatchEvent(new Event('pagehide'));
    });
    await page.locator('.player').focus();
    await page.keyboard.press('k');
    await page.waitForFunction(() => {
      const { state, video } = Muninn.watch;
      return !state().terminal && !video.seeking && !video.paused && video.currentTime < 2;
    });
    await finishFile(2);
    await page.evaluate(() => {
      window.dispatchEvent(new Event('pagehide'));
      Muninn.watch.leave();
    });
    assert.deepEqual(reports.filter(r => r.position_seconds === end.position_seconds).map(r => r.ended), [true, true]);
  } catch (error) {
    // Bound the snapshot even if Chromium is unresponsive. Never dump URLs or error text.
    const playback = page && await Promise.race([page.evaluate(() => {
      const { state, video: v } = window.Muninn?.watch || {};
      const c = state?.();
      const a = c?.attachment;
      const src = v?.currentSrc;
      return {
        engine: c?.engine, status: c?.status?.playback?.state,
        src: src ? (src.startsWith('blob:') ? 'blob' : c?.kind) : 'none',
        mediaSource: a?.mediaSource?.readyState,
        ownsMedia: !!a && !a.retired && a.media === v && (!a.engine || a.engine.media === v),
        srcMatches: !!src && a?.nativeSrc === src,
        startupPaused: !!window.eofStartupVideo, nativeHls: !!v?.canPlayType('application/vnd.apple.mpegurl'),
        resumeDone: c?.resumeDone, exactTarget: c?.exactResume?.target, endEdge: c?.endSignal?.edge,
        terminal: !!c?.terminal, watchError: (c?.recoveryError || c?.mediaError || c?.error)?.reason,
        ready: v?.readyState, network: v?.networkState, mediaError: v?.error?.code,
        paused: v?.paused, seeking: v?.seeking, ended: v?.ended, time: v?.currentTime, duration: v?.duration,
      };
    }).catch(() => null), delay(1000, null, { ref: false })]);
    console.error('EOF fixture state:', JSON.stringify({ playback, manifests: manifests.slice(-8), exactReads, fileReads,
      reports: reports.slice(-6).map(r => [r.position_seconds, r.duration_seconds, !!r.ended]) }));
    throw error;
  } finally {
    releaseEntry();
    releaseIngest?.();
    await browser?.close();
    server.close();
  }
});
