'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const Q = require('../queue.js');
const L = require('../lib.js');

const ORIGIN = 'http://127.0.0.1:47871';
const file = url_path => ({ ready: true, kind: 'file', url_path });
const hls = url_path => ({ ready: true, kind: 'hls', url_path });

test('only device-cache routes are playable, including a still-growing disk-backed HLS cache', () => {
  assert.equal(L.mediaUrl(file('/media/abcdefghijk.720'), ORIGIN, 'secret token'),
    ORIGIN + '/media/abcdefghijk.720?token=secret%20token');
  assert.equal(L.mediaUrl({ ...hls('/h/TOKEN/abcdefghijk.720/index.m3u8'), progress: 0.1, complete: false }, ORIGIN, 'TOKEN'),
    ORIGIN + '/h/TOKEN/abcdefghijk.720/index.m3u8');
  assert.equal(L.mediaUrl(hls('/h/TOKEN/abcdefghijk.720.local.42/index.m3u8'), ORIGIN, 'TOKEN'),
    ORIGIN + '/h/TOKEN/abcdefghijk.720.local.42/index.m3u8');
  assert.equal(L.mediaUrl({ ...file('/media/abcdefghijk.720'), ready: false }, ORIGIN, 'TOKEN'), null);
  assert.equal(L.mediaUrl(null, ORIGIN, 'TOKEN'), null);
});

test('remote origins cannot turn cache metadata into remote media playback', () => {
  for (const origin of ['https://server.example', 'http://192.168.1.2:47871', 'http://100.117.89.46:47871',
    'https://www.youtube.com', 'http://127.0.0.1.evil.test', 'http://user:pass@127.0.0.1:47871',
    'file://', 'data:text/plain,', '', undefined]) {
    assert.equal(L.mediaUrl(file('/media/abcdefghijk.720'), origin, 'TOKEN'), null, String(origin));
    assert.equal(L.mediaUrl(hls('/h/TOKEN/abcdefghijk.720/index.m3u8'), origin, 'TOKEN'), null, String(origin));
  }
  for (const origin of ['http://127.0.0.1:47871', 'http://localhost:47871', 'http://[::1]:47871']) {
    assert.equal(L.mediaUrl(file('/media/abcdefghijk.720'), origin, 'TOKEN'),
      origin + '/media/abcdefghijk.720?token=TOKEN');
  }
});

test('external URLs, upstream feeders, traversal, and arbitrary routes never become player sources', () => {
  const rejected = [
    'https://rr1.googlevideo.com/videoplayback', '//server.example/media/abc',
    'blob:http://127.0.0.1:47871/id', 'data:video/mp4;base64,AAAA',
    '/s/TOKEN/upstream', '/api/watch/abcdefghijk', '/thumb/abcdefghijk',
    '/media/', '/media/..', '/media/.', '/media/../s/upstream',
    '/media/%2e%2e', '/media/%2e%2e%2fs%2fupstream', '/media/abc%2fdef',
    '/media/abc\\def', '/media/abc\n', '/media/abc\r',
    '/media/abc?redirect=https://server.example', '/media/abc#fragment',
  ];
  for (const url of rejected) assert.equal(L.mediaUrl(file(url), ORIGIN, 'TOKEN'), null, url);
  for (const url of ['/h/TOKEN/job/../index.m3u8', '/h/TOKEN/../index.m3u8',
    '/h/TOKEN/%2e%2e/index.m3u8', '/h/TOKEN/job/video.ts', '/h/TOKEN/job/index.m3u8?remote=1',
    '/h/TOKEN/job/index.m3u8#fragment', '/media/abcdefghijk.720']) {
    assert.equal(L.mediaUrl(hls(url), ORIGIN, 'TOKEN'), null, url);
  }
  assert.equal(L.mediaUrl(file('/h/TOKEN/job/index.m3u8'), ORIGIN, 'TOKEN'), null);
  for (const kind of ['remote', 'stream', 'youtube', '', undefined]) {
    assert.equal(L.mediaUrl({ ready: true, kind, url_path: '/media/abcdefghijk.720' }, ORIGIN, 'TOKEN'), null);
  }
});

// Run the complete production watch module, not a copied Keep implementation or
// a source-pattern assertion. This DOM/media model proves JS behavior only; real
// WebKit playback, focus, native tabs, and packaging remain macOS smoke gates.
function watchHarness(promote = () => Promise.resolve({}), options = {}) {
  const elements = [];
  const handlers = new Map();
  const timeouts = new Map(), intervals = new Map();
  let now = 100_000, timerId = 0;
  const schedule = (map, fn, delay) => (map.set(++timerId, { fn, delay }), timerId);
  class Element {
    constructor(tag, props = {}) {
      this.tagName = tag.toUpperCase();
      this.props = props;
      this.children = [];
      this.dataset = {};
      this.attributes = new Map();
      this.listeners = new Map();
      this.style = { removeProperty(name) { delete this[name]; }, setProperty(name, value) { this[name] = value; } };
      const classes = new Set((props.class || '').split(' ').filter(Boolean));
      this.classList = {
        add: (...names) => names.forEach(name => classes.add(name)),
        remove: (...names) => names.forEach(name => classes.delete(name)),
        contains: name => classes.has(name),
        toggle(name, force) { const enabled = force === undefined ? !classes.has(name) : force; enabled ? classes.add(name) : classes.delete(name); return enabled; },
      };
      this.textContent = props.text || '';
      this.hidden = !!props.hidden;
      this.value = props.value || '';
      this.paused = true;
      this.ended = false;
      this.readyState = 0;
      this.time = 0;
      this.assignments = [];
      this.duration = NaN;
      this.currentSrc = '';
      this.src = '';
      this.volume = 1;
      this.playbackRate = 1;
      this.seekable = this.buffered = { length: 0 };
      this.mediaOperations = [];
      elements.push(this);
    }
    get currentTime() { return this.time; }
    set currentTime(time) {
      this.assignments.push(time);
      this.time = time;
      if (options.nativeSeeks) { this.seeking = true; this.ended = false; }
    }
    append(...children) { for (const child of children.flat()) if (child != null) { this.children.push(child); if (typeof child === 'object') child.parentElement = this; } }
    replaceChildren(...children) { this.children = []; this.append(...children); }
    insertBefore(child) { this.append(child); }
    querySelector() { return null; }
    addEventListener(type, callback) { if (!this.listeners.has(type)) this.listeners.set(type, []); this.listeners.get(type).push(callback); }
    removeEventListener(type, callback) { this.listeners.set(type, (this.listeners.get(type) || []).filter(fn => fn !== callback)); }
    emit(type) { for (const callback of [...(this.listeners.get(type) || [])]) callback({ type, target: this }); }
    setAttribute(name, value) { this.attributes.set(name, String(value)); }
    removeAttribute(name) { this.attributes.delete(name); if (name === 'src') this.src = ''; }
    getBoundingClientRect() { return { x: 0, y: 0, width: 100, height: 100, toJSON: () => ({}) }; }
    play() { this.mediaOperations.push('play'); this.paused = false; return Promise.resolve(); }
    pause() { this.mediaOperations.push('pause'); this.paused = true; }
    load() { this.mediaOperations.push('load'); this.readyState = 0; this.ended = false; this.seeking = false; this.time = 0; this.currentSrc = ''; }
    canPlayType() { return options.nativeHls ? 'probably' : ''; }
  }
  const nodes = new Map();
  const select = selector => { if (!nodes.has(selector)) nodes.set(selector, new Element('div')); return nodes.get(selector); };
  const calls = [];
  const tab = { id: 1, video_id: 'abcdefghijk', face: 'watch' };
  const M = {
    L, origin: ORIGIN, token: 'TOKEN', settings: {}, tabs: { active: 1, list: [tab] },
    h(tag, props, ...children) { const element = new Element(tag, props); element.append(...children); return element; },
    $: select,
    icon: name => new Element('span', { text: name }),
    setText(element, text) { element.textContent = text; },
    setHidden(element, hidden) { element.hidden = !!hidden; },
    setCls(element, name, enabled) { element.classList.toggle(name, enabled); },
    setAttr(element, name, value) { value == null ? element.removeAttribute(name) : element.setAttribute(name, value); },
    invoke(cmd, args) { calls.push({ cmd, args, url: '' }); return Promise.resolve(); },
    refreshTabs() { return Promise.resolve(); },
    api(method, url, body) {
      calls.push({ method, url, body });
      if (method === 'POST' && url.endsWith('/promote')) return promote(url);
      if (url.startsWith('/api/watch/') && options.status) return Promise.resolve(
        typeof options.status === 'function' ? options.status(method) : options.status);
      if (method === 'GET' && url.startsWith('/api/entries/') && options.entry) return Promise.resolve(
        typeof options.entry === 'function' ? options.entry() : options.entry);
      if (url.startsWith('/api/video/') && options.detail) return Promise.resolve(options.detail);
      // Hold unrelated detail/watch refreshes instead of inventing remote data.
      return new Promise(() => {});
    },
    flashError() {},
    errText: error => error?.message || String(error),
  };
  const document = { querySelector: selector => selector === 'dialog[open]' ? null : select(selector), body: new Element('body'), createElement: tag => new Element(tag), addEventListener() {} };
  const window = { Muninn: M, MuninnQueue: Q, addEventListener(type, fn) { handlers.set(type, fn); } };
  vm.runInNewContext(fs.readFileSync(path.join(__dirname, '../watch.js'), 'utf8'), {
    window, document, URL, URLSearchParams, console, Date: { now: () => now },
    localStorage: { getItem: () => null, setItem() {} },
    setTimeout: (fn, delay) => schedule(timeouts, fn, delay), clearTimeout: id => timeouts.delete(id),
    setInterval: (fn, delay) => schedule(intervals, fn, delay), clearInterval: id => intervals.delete(id),
    requestAnimationFrame: () => 1,
  }, { filename: 'watch.js' });
  M.watch.sync(tab);
  const state = M.watch.state();
  const video = M.watch.video;
  if (options.seed !== false) Object.assign(state, {
    sourceSet: true, resumeDone: true, kind: 'file', playbackEntry: 'abcdefghijk.720', declaredDuration: 600,
    sourceInstance: 'initial-attachment',
    completionPolicy: { action: 'delete', completion_percent: 95, cleanup_delay_seconds: 86400 },
    status: { playback: { ready: true, kind: 'file', duration_seconds: 600, url_path: '/media/abcdefghijk.720' } },
    detail: { entries: [{ id: 'abcdefghijk.360', protected: true }, { id: 'abcdefghijk.720', protected: false }] },
  });
  if (options.seed !== false) Object.assign(video, { paused: false, currentTime: 570, duration: 600, readyState: 4,
    src: ORIGIN + '/media/abcdefghijk.720?token=TOKEN', currentSrc: ORIGIN + '/media/abcdefghijk.720?token=TOKEN' });
  const keep = elements.find(element => element.props.text === 'Keep' && typeof element.props.onclick === 'function');
  const prompt = elements.find(element => element.props['aria-label'] === 'Keep this video');
  const marker = elements.find(element => element.props.id === 'player-cleanup-point');
  assert.ok(keep && prompt && marker);
  return { M, calls, state, video, keep, prompt, marker, elements,
    advance(ms) { now += ms; for (const { fn } of intervals.values()) fn(); },
    async poll() { const timer = timeouts.get(state.pollTimer); assert.ok(timer); timeouts.delete(state.pollTimer); await timer.fn(); },
    reporterTick() { for (const { fn, delay } of intervals.values()) if (delay === 5000) fn(); },
    key(key) { handlers.get('keydown')({ key, preventDefault() {} }); },
    pagehide() { handlers.get('pagehide')(); },
    reports() { return calls.filter(call => call.url === '/api/ingest/playback').map(call => call.body); },
    queueMoves() { return calls.filter(call => call.cmd === 'tab_open_video'); },
  };
}

test('the actual player never attaches or starts rejected remote, feeder, or unready sources', async () => {
  for (const playback of [
    file('https://rr1.googlevideo.com/videoplayback'),
    hls('//server.example/h/TOKEN/job/index.m3u8'),
    hls('/s/TOKEN/upstream'),
    { ...file('/media/abcdefghijk.720'), ready: false },
  ]) {
    const h = watchHarness(undefined, { seed: false, status: { playback } });
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(h.state.sourceSet, false, playback.url_path);
    assert.equal(h.video.src, '', playback.url_path);
    assert.equal(h.video.mediaOperations.includes('play'), false, playback.url_path);
    assert.equal(h.calls.some(call => call.url.startsWith('http') || call.url === '/api/cache'), false);
  }
});

test('the actual player attaches a growing HLS cache through the local route only', async () => {
  const url_path = '/h/TOKEN/abcdefghijk.720/index.m3u8';
  const h = watchHarness(undefined, { seed: false, nativeHls: true,
    status: { playback: { ...hls(url_path), state: 'streaming', phase: 'caching', progress: 0.1, segments: 3 } } });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(h.state.sourceSet, true);
  assert.equal(h.video.src, ORIGIN + url_path);
  assert.equal(h.video.mediaOperations.includes('play'), true);
});

test('the existing Keep prompt appears at 95% without interrupting playback and protects this exact copy', async () => {
  const h = watchHarness();
  const before = { src: h.video.src, time: h.video.currentTime, operations: [...h.video.mediaOperations] };
  h.video.currentTime = 569;
  h.video.emit('timeupdate');
  assert.equal(h.prompt.hidden, true);
  h.video.currentTime = 570;
  h.video.emit('timeupdate');
  assert.equal(h.prompt.hidden, false);
  assert.equal(h.marker.style.left, '95%');
  await h.keep.props.onclick();
  assert.deepEqual(h.calls.filter(call => call.url.endsWith('/promote')),
    [{ method: 'POST', url: '/api/entries/abcdefghijk.720/promote', body: undefined }]);
  assert.equal(h.state.keptEntries.has('abcdefghijk.720'), true);
  assert.equal(h.state.keptEntries.has('abcdefghijk.360'), false);
  assert.equal(h.prompt.hidden, true);
  assert.equal(h.video.src, before.src);
  assert.equal(h.video.currentTime, before.time);
  assert.equal(h.video.paused, false);
  assert.deepEqual(h.video.mediaOperations, before.operations);
  assert.equal(h.calls.some(call => call.url === '/api/cache'), false, 'Keep must not download another quality');
});

test('double-clicking Keep shares the in-flight action instead of requesting another copy', async () => {
  let finish;
  const h = watchHarness(() => new Promise(resolve => { finish = resolve; }));
  const first = h.keep.props.onclick();
  await h.keep.props.onclick();
  assert.equal(h.calls.filter(call => call.url.endsWith('/promote')).length, 1);
  assert.equal(h.keep.disabled, true);
  finish({});
  await first;
  assert.equal(h.keep.disabled, false);
  assert.equal(h.video.paused, false);
});

test('a delayed Keep acknowledgement still protects the copy that was playing when clicked', async () => {
  let finish;
  const h = watchHarness(() => new Promise(resolve => { finish = resolve; }));
  const keeping = h.keep.props.onclick();
  h.state.playbackEntry = 'abcdefghijk.audio';
  finish({});
  await keeping;
  assert.equal(h.state.keptEntries.has('abcdefghijk.720'), true);
  assert.equal(h.state.keptEntries.has('abcdefghijk.audio'), false);
  assert.deepEqual(h.calls.filter(call => call.url.endsWith('/promote')).map(call => call.url),
    ['/api/entries/abcdefghijk.720/promote']);
  assert.equal(h.video.paused, false);
});

test('the Keep threshold follows an existing custom policy rather than imposing new defaults', () => {
  const h = watchHarness();
  h.state.completionPolicy.completion_percent = 80;
  h.state.completionPolicy.cleanup_delay_seconds = 7200;
  h.video.currentTime = 479;
  h.video.emit('timeupdate');
  assert.equal(h.prompt.hidden, true);
  h.video.currentTime = 480;
  h.video.emit('timeupdate');
  assert.equal(h.prompt.hidden, false);
  assert.equal(h.marker.style.left, '80%');
  assert.equal(h.state.completionPolicy.cleanup_delay_seconds, 7200);
  h.state.completionPolicy.action = 'keep';
  h.video.emit('timeupdate');
  assert.equal(h.prompt.hidden, true);
  assert.equal(h.video.paused, false);
});

test('a failed Keep remains retryable and never falsely marks a copy as protected', async () => {
  let attempts = 0;
  const h = watchHarness(() => ++attempts === 1 ? Promise.reject(new Error('temporary write failure')) : Promise.resolve({}));
  await h.keep.props.onclick();
  assert.equal(h.state.keptEntries?.has('abcdefghijk.720') || false, false);
  assert.equal(h.prompt.hidden, false);
  assert.equal(h.keep.disabled, false);
  assert.match(h.state.keepPointError, /Try again/);
  assert.equal(h.video.paused, false);
  await h.keep.props.onclick();
  assert.equal(h.state.keptEntries.has('abcdefghijk.720'), true);
  assert.equal(attempts, 2);
});

const entryId = 'abcdefghijk.720';
const growingPath = '/h/TOKEN/' + entryId + '/index.m3u8';
const finishedPath = '/media/' + entryId;
const finished = { ...file(finishedPath), entry_id: entryId, state: 'cached', progress: 1 };
const growing = { ...hls(growingPath), entry_id: entryId, state: 'streaming', progress: 0.1 };
const exactEntry = { id: entryId, video_id: 'abcdefghijk', status: 'complete', ext: 'mp4', media_url: finishedPath };
const flush = () => new Promise(resolve => setImmediate(resolve));
const range = end => ({ length: 1, start: () => 0, end: () => end });

function metadata(media, duration, available = duration) {
  Object.assign(media, { currentSrc: media.src, readyState: 4, duration, seekable: range(available) });
  media.emit('loadedmetadata');
}
function seeked(media, time = media.currentTime) {
  Object.assign(media, { time, seeking: false });
  media.emit('seeked');
}
function reachEOF(media) {
  Object.assign(media, { time: media.duration, paused: true, ended: true });
  media.emit('pause'); // Chromium can dispatch pause before ended.
  media.emit('ended');
}
function queue(h) {
  h.state.queue = { index: 0, list_id: 'PL-fixture', items: [{ id: 'abcdefghijk' }, { id: 'nextvideo00' }] };
}
async function openGrowing(options = {}) {
  const h = watchHarness(undefined, { seed: false, nativeHls: true, nativeSeeks: true,
    detail: { position_seconds: 0, entries: [{ id: entryId, status: 'downloading' }] },
    status: { playback: growing }, ...options });
  await flush();
  assert.equal(h.video.src, ORIGIN + growingPath);
  return h;
}

for (const declared of [undefined, 600.6]) {
  test(`finite growing media is availability, not original duration (${declared ?? 'unknown'})`, async () => {
    const h = await openGrowing({
      detail: { position_seconds: 41, entries: [{ id: entryId, status: 'downloading' }] },
      status: method => ({ playback: method === 'POST' ? { ...growing, duration_seconds: declared } : finished,
        completion_policy: { action: 'delete', completion_percent: 95 } }),
    });
    metadata(h.video, 45, 37);
    assert.deepEqual(h.video.assignments, [], 'wait for the saved point rather than resetting it to zero');
    assert.deepEqual(h.reports(), []);
    h.video.seekable = range(45);
    h.video.emit('timeupdate');
    assert.deepEqual(h.video.assignments, [41]);
    h.pagehide();
    assert.deepEqual(h.reports(), [], 'an assignment is not a confirmed resume');
    seeked(h.video);
    await h.poll();
    assert.equal(h.state.status.playback, finished);
    assert.equal(h.video.src, ORIGIN + growingPath, 'observing cached status does not replace the attachment');
    h.video.time = 44.9;
    h.video.emit('timeupdate');
    h.pagehide();
    const last = h.reports().at(-1);
    assert.equal(last.position_seconds, 44);
    assert.equal(last.duration_seconds, declared ? 601 : null);
    assert.equal(h.marker.hidden, !declared);
    assert.equal(h.prompt.hidden, true, 'Keep threshold does not follow the growing edge');
    const available = h.elements.find(el => el.props.class === 'pc-avail');
    assert.equal(available.style.width, declared ? '7.49%' : '100.00%');
  });
}

for (const endpoint of [30.75, 30.8, 60]) {
  test(`retained HLS checks exact completed-file metadata before using its edge (copy ${endpoint}s)`, async () => {
    let answer;
    const h = await openGrowing({
      status: method => ({ playback: method === 'POST' ? { ...growing, duration_seconds: endpoint > 30.75 ? 25 : undefined } : finished }),
      entry: () => new Promise(resolve => { answer = resolve; }),
    });
    metadata(h.video, 30.75);
    queue(h);
    await h.poll();
    reachEOF(h.video);
    h.pagehide();
    assert.equal(h.state.status.playback, finished);
    assert.equal(h.video.src, ORIGIN + growingPath);
    assert.deepEqual(h.reports(), []);
    assert.equal(h.queueMoves().length, 0);
    assert.deepEqual(h.calls.filter(c => c.url.startsWith('/api/entries/')).map(c => c.url), ['/api/entries/' + entryId]);
    answer(exactEntry);
    await flush();
    const probe = h.elements.find(el => el.tagName === 'VIDEO' && el !== h.video);
    assert.ok(probe, 'use a native metadata probe, not the current HLS playlist or a seek to End');
    assert.equal(probe.src, ORIGIN + finishedPath + '?token=TOKEN');
    assert.equal(probe.preload, 'metadata');
    assert.equal(probe.parentElement, undefined);
    metadata(probe, endpoint, 10);
    assert.equal(h.queueMoves().length, 0, 'duration alone is inconclusive');
    probe.seekable = range(endpoint);
    probe.emit('progress');
    assert.deepEqual(probe.assignments, []);
    assert.equal(probe.src, '', 'the detached probe releases its source');
    if (endpoint === 30.75) {
      assert.deepEqual(h.reports().map(r => [r.ended, r.position_seconds, r.duration_seconds]), [[true, 30, 31]]);
      assert.equal(h.queueMoves().length, 1);
      h.video.emit('ended');
      h.video.emit('pause');
      h.pagehide();
      h.M.watch.leave();
      assert.equal(h.reports().length, 1);
      assert.equal(h.queueMoves().length, 1);
      return;
    }
    assert.equal(h.video.src, ORIGIN + finishedPath + '?token=TOKEN');
    metadata(h.video, endpoint);
    assert.deepEqual(h.video.assignments, [30.75], 'resume at the unclamped old edge, not the declared end');
    assert.equal(h.video.paused, true, 'do not play before recovery is confirmed');
    h.video.seeking = false;
    h.advance(500);
    h.pagehide();
    assert.deepEqual(h.reports(), []);
    assert.equal(h.queueMoves().length, 0);
    seeked(h.video);
    assert.equal(h.state.exactResume, null);
    assert.equal(h.video.paused, false);
    reachEOF(h.video);
    assert.equal(h.reports().filter(r => r.ended).length, 1);
    assert.equal(h.queueMoves().length, 1);
  });
}

for (const entry of [{ ...exactEntry, status: 'downloading' }, { ...exactEntry, id: 'abcdefghijk.360' }, exactEntry]) {
  test(`unproven retained HLS EOF reaches bounded recovery error (${entry.id}, ${entry.status})`, async () => {
    const h = await openGrowing({ entry });
    metadata(h.video, 45);
    queue(h);
    reachEOF(h.video);
    await flush();
    const probe = h.elements.find(el => el.tagName === 'VIDEO' && el !== h.video);
    if (entry === exactEntry) {
      assert.ok(probe);
      metadata(probe, 45, 20);
    } else assert.equal(probe, undefined);
    h.advance(10_001);
    assert.match(h.state.recoveryError.detail, /Retry/);
    assert.equal(h.state.recoveryPosition, 45);
    if (probe) assert.equal(probe.src, '');
    h.pagehide();
    h.M.watch.leave();
    assert.deepEqual(h.reports(), []);
    assert.equal(h.queueMoves().length, 0);
  });
}

test('a late exact-entry response cannot use an EOF after leaving Watch', async () => {
  let resolve;
  const h = await openGrowing({ entry: () => new Promise(done => { resolve = done; }) });
  metadata(h.video, 45);
  queue(h);
  reachEOF(h.video);
  h.M.watch.leave();
  resolve(exactEntry);
  await flush();
  assert.equal(h.elements.filter(el => el.tagName === 'VIDEO').length, 1);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

async function openFinal() {
  const h = watchHarness(undefined, { seed: false, nativeSeeks: true, status: { playback: finished },
    detail: { position_seconds: 0, entries: [] } });
  await flush();
  metadata(h.video, 60.6);
  queue(h);
  return h;
}

test('provisional seek EOF is not completion; rollback needs its own native confirmation', async () => {
  const h = await openFinal();
  const { video } = h;
  video.time = 24.375;
  video.paused = true;
  h.state.playIntent = false;
  h.key('End');
  assert.equal(video.currentTime, 60.6, 'End uses the real native endpoint');
  reachEOF(video); // Assignment has not produced seeked.
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  h.advance(12_001);
  assert.equal(h.state.exactResume.target, 24.375);
  metadata(video, 60.6);
  assert.equal(video.currentTime, 24.375);
  seeked(video, 24); // Native engine clamped/rounded to the wrong position.
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  h.advance(3001);
  assert.equal(video.currentTime, 24.375);
  seeked(video);
  assert.equal(h.state.exactResume, null);
  assert.equal(video.paused, true, 'rollback preserves pause intent');
  assert.deepEqual(h.reports().map(r => [r.ended, r.position_seconds, r.duration_seconds]), [[undefined, 24, 61]]);
});

test('confirmed EOF latches shared ingestion; paused key End and confirmed replay still work', async () => {
  const h = await openFinal();
  const { video } = h;
  video.time = 58;
  video.paused = true;
  h.state.playIntent = false;
  h.key('End');
  seeked(video); // Some engines do not fire ended for an assignment while paused.
  assert.equal(video.currentTime, 60.6);
  assert.equal(video.paused, true);
  assert.equal(h.queueMoves().length, 0);
  reachEOF(video);
  assert.equal(h.reports().filter(r => r.ended).length, 1);
  assert.equal(h.queueMoves().length, 1);
  const count = h.reports().length;
  video.emit('play'); // Arm the actual reporter timer despite a stale event at EOF.
  h.reporterTick();
  video.emit('pause');
  h.pagehide();
  assert.equal(h.reports().length, count);
  h.key('k');
  assert.equal(video.currentTime, 0);
  h.pagehide();
  assert.equal(h.reports().length, count, 'replay assignment alone does not release the latch');
  seeked(video);
  assert.equal(video.paused, false);
  assert.equal(h.reports().at(-1).position_seconds, 0);
  reachEOF(video);
  assert.equal(h.queueMoves().length, 2);
  assert.deepEqual(h.reports().filter(r => r.ended).map(r => [r.position_seconds, r.duration_seconds]), [[60, 61], [60, 61]]);
  const again = h.reports().length;
  h.M.watch.leave();
  assert.equal(h.reports().length, again);
});
