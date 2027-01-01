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
  const schedule = (map, fn, delay) => (map.set(++timerId, { fn, delay, at: now + delay }), timerId);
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
    replaceWith(other) { const parent = this.parentElement; parent.children[parent.children.indexOf(this)] = other; other.parentElement = parent; this.parentElement = null; }
    replaceChildren(...children) { this.children = []; this.append(...children); }
    insertBefore(child) { this.append(child); }
    querySelector(tag) { return this.children.find(child => child?.tagName === tag.toUpperCase()) || null; }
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
    isMock: options.isMock, mockHlsJs: options.mockHlsJs,
    h(tag, props, ...children) { const element = new Element(tag, props); element.append(...children); return element; },
    $: select,
    icon: name => new Element('span', { text: name }),
    setText(element, text) { element.textContent = text; },
    setHidden(element, hidden) { element.hidden = !!hidden; },
    setCls(element, name, enabled) { element.classList.toggle(name, enabled); },
    setAttr(element, name, value) { value == null ? element.removeAttribute(name) : element.setAttribute(name, value); },
    invoke(cmd, args) { calls.push({ cmd, args, url: '' }); return Promise.resolve(options.invoke?.(cmd, args)); },
    refreshTabs() { return Promise.resolve(); },
    api(method, url, body, opts) {
      calls.push({ method, url, body, ...(opts && { opts }) });
      if (method === 'POST' && url.endsWith('/promote')) return promote(url);
      const response = options.request?.(method, url, body);
      if (response !== undefined) return Promise.resolve(response);
      if (url === '/api/ingest/playback') return Promise.resolve({ ok: true });
      if (url.startsWith('/api/watch/') && options.status) return Promise.resolve(
        typeof options.status === 'function' ? options.status(method) : options.status);
      if (method === 'GET' && url.startsWith('/api/entries/') && options.entry) return Promise.resolve(
        typeof options.entry === 'function' ? options.entry() : options.entry);
      if (url.startsWith('/api/video/') && options.detail) return Promise.resolve(typeof options.detail === 'function' ? options.detail() : options.detail)
        .then(detail => ({ video_id: tab.video_id, comments: null, ...detail }));
      if (url.includes('/playback/stop?')) return Promise.resolve({});
      // Hold unrelated detail/watch refreshes instead of inventing remote data.
      return new Promise(() => {});
    },
    flashError() {},
    errText: error => error?.message || String(error),
  };
  const document = { querySelector: selector => selector === 'dialog[open]' ? null : select(selector), body: new Element('body'), head: new Element('head'), createElement: tag => new Element(tag), addEventListener() {} };
  const window = { Muninn: M, MuninnQueue: Q, MuninnComments: { render: row => M.h('article', { text: row.text }) }, Hls: options.Hls, addEventListener(type, fn) { handlers.set(type, fn); } };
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
  if (options.seed !== false) state.attachment = { media: video, nativeSrc: video.currentSrc };
  const keep = elements.find(element => element.props.text === 'Keep' && typeof element.props.onclick === 'function');
  const prompt = elements.find(element => element.props['aria-label'] === 'Keep this video');
  const marker = elements.find(element => element.props.id === 'player-cleanup-point');
  assert.ok(keep && prompt && marker);
  return { M, calls, get state() { return M.watch.state(); }, window, get video() { return M.watch.video; }, keep, prompt, marker, elements,
    advance(ms) { now += ms; for (const { fn } of intervals.values()) fn(); },
    // Drive only one-shot timers: no media events, Watch poll responses or UI ticks.
    elapse(ms) {
      const end = now + ms;
      for (;;) {
        const due = [...timeouts].filter(([, timer]) => timer.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        const [id, timer] = due;
        timeouts.delete(id);
        now = Math.max(now, timer.at);
        timer.fn();
      }
      now = end;
    },
    async poll() { const id = M.watch.state().pollTimer; const timer = timeouts.get(id); assert.ok(timer); timeouts.delete(id); now = Math.max(now, timer.at); await timer.fn(); },
    reporterTick() { for (const { fn, delay } of intervals.values()) if (delay === 5000) fn(); },
    key(key, modifiers) { handlers.get('keydown')({ key, ...modifiers, preventDefault() {} }); },
    pagehide() { handlers.get('pagehide')(); },
    ingests() { return calls.filter(call => call.url === '/api/ingest/playback'); },
    reports() { return this.ingests().map(call => call.body); },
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

const textOf = (h, cls) => h.elements.find(element => element.props.class === cls)?.textContent;
const apiError = (message, status) => Object.assign(new Error(message), { status });

test('Keep on a copy the cache cap already deleted says so, hides the prompt and logs why', async () => {
  const h = watchHarness(() => Promise.reject(apiError('no such entry', 404)));
  h.video.currentTime = 570;
  h.video.emit('timeupdate');
  assert.equal(h.prompt.hidden, false);
  await h.keep.props.onclick();
  assert.equal(h.state.goneEntries.has('abcdefghijk.720'), true);
  assert.equal(h.state.keptEntries?.has('abcdefghijk.720') || false, false);
  assert.equal(h.prompt.hidden, true, 'a copy that no longer exists cannot be offered for Keep');
  assert.doesNotMatch(String(h.state.keepPointError || ''), /Try again/);
  assert.match(textOf(h, 'pn-notice'), /already removed from disk to free space/);
  assert.equal(textOf(h, 'pn-stream'), 'Playing from memory');
  const log = h.calls.find(call => call.url === '/api/logs' && /ui\.keep\.failed/.test(call.body.event));
  assert.ok(log, 'the failure reason must reach the diagnostics log');
  assert.equal(JSON.parse(log.body.message).status, 404);
  assert.equal(h.video.paused, false, 'playback of the buffered copy is never interrupted');
});

test('a real Keep failure still offers Try again and still logs its status', async () => {
  const h = watchHarness(() => Promise.reject(apiError('disk write failed', 500)));
  h.video.currentTime = 570;
  h.video.emit('timeupdate');
  await h.keep.props.onclick();
  assert.match(h.state.keepPointError, /Try again/);
  assert.equal(h.state.goneEntries?.has('abcdefghijk.720') || false, false);
  assert.equal(h.prompt.hidden, false);
  assert.equal(JSON.parse(h.calls.find(call => /ui\.keep\.failed/.test(call.body?.event || '')).body.message).status, 500);
});

test('when the native tab list says the playing copy left the disk, the player stops claiming it is on disk', async () => {
  const complete = { id: 'abcdefghijk.720', status: 'complete', protected: false, actual_height: 720, variant: '720' };
  let listed = [complete];
  const h = watchHarness(undefined, { detail: () => ({ entries: listed }) });
  h.state.detail = { entries: [complete] };
  const tab = h.M.tabs.list[0];
  tab.media_cache = { state: 'cached', variant: '720' };
  h.M.watch.mediaStateChanged(h.M.tabs.list);
  h.video.currentTime = 570;
  h.video.emit('timeupdate');
  assert.equal(h.prompt.hidden, false);
  // The cache cap deletes the file; the native list turns to "missing" while the video element keeps playing.
  listed = [];
  tab.media_cache = { state: 'missing' };
  h.M.watch.mediaStateChanged(h.M.tabs.list);
  await flush(); await flush();
  assert.equal(h.state.goneEntries.has('abcdefghijk.720'), true);
  assert.deepEqual(h.state.detail.entries, []);
  assert.equal(h.prompt.hidden, true);
  assert.match(textOf(h, 'pn-stream'), /from memory/);
  assert.equal(h.video.paused, false);
  // The file comes back (re-download finished): the claim returns with it.
  listed = [complete];
  tab.media_cache = { state: 'cached', variant: '720' };
  h.M.watch.mediaStateChanged(h.M.tabs.list);
  await flush(); await flush();
  assert.equal(h.state.goneEntries.has('abcdefghijk.720'), false);
});

test('a copy that never finished is not reported as removed from disk (missing native state, empty entry list)', async () => {
  // Fixtures and failed downloads play or fail with no complete row; the native state is "missing" from the start.
  const h = watchHarness(undefined, { detail: () => ({ entries: [] }) });
  h.state.detail = { entries: [] };
  const tab = h.M.tabs.list[0];
  tab.media_cache = { state: 'missing' };
  h.M.watch.mediaStateChanged(h.M.tabs.list);
  await flush(); await flush();
  assert.equal(h.state.goneEntries?.size || 0, 0);
  assert.notEqual(textOf(h, 'pn-stream'), 'Playing from memory');
  tab.media_cache = { state: 'failed' };
  h.M.watch.mediaStateChanged(h.M.tabs.list);
  await flush(); await flush();
  assert.equal(h.state.goneEntries?.size || 0, 0);
});

test('a media-state change during an in-flight detail read waits for it instead of cancelling it', async () => {
  const complete = { id: 'abcdefghijk.720', status: 'complete', protected: false, actual_height: 720, variant: '720' };
  let release;
  let listed = [complete];
  const h = watchHarness(undefined, { detail: () => new Promise(resolve => { const snapshot = listed; release = () => resolve({ entries: snapshot }); }) });
  await flush();
  const first = h.state.detailRequest;
  assert.ok(first, 'a detail read is in flight');
  h.state.detail = { entries: [complete] };
  h.state.seenComplete = new Set(['abcdefghijk.720']);
  h.M.tabs.list[0].media_cache = { state: 'missing' };
  listed = [];
  h.M.watch.mediaStateChanged(h.M.tabs.list);
  assert.equal(h.state.detailRequest, first, 'the in-flight request is not replaced');
  release(); await flush(); await flush();
  release(); await flush(); await flush();
  assert.equal(h.state.goneEntries.has('abcdefghijk.720'), true, 're-read after the landed request sees the deleted copy');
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

test('a shrinking HLS timeline that waits without EOF continues on disk without advancing the queue', async () => {
  const h = await openGrowing({entry:exactEntry});
  const old = h.video, pos = 382.40577;
  metadata(old, 427.466);
  queue(h);
  old.emit('playing');
  Object.assign(old, {time:pos, duration:382.5, readyState:2, seekable:range(382.5)});
  old.emit('timeupdate');
  old.emit('waiting');
  h.advance(2000);
  await flush();
  assert.equal(h.video, old);
  h.advance(500);
  await flush();
  assert.equal(h.video.src, ORIGIN + finishedPath + '?token=TOKEN');
  metadata(h.video, 427.53);
  assert.deepEqual(h.video.assignments, [pos]);
  assert.equal(h.video.paused, true);
  seeked(h.video);
  assert.equal(h.video.paused, false);
  assert.equal(h.queueMoves().length, 0);
  assert.equal(h.reports().some(r=>r.ended), false);
});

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
      await flush();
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
    await flush(); // The recovery seek's progress is sent before EOF.
    assert.equal(h.reports().filter(r => r.ended).length, 1);
    assert.equal(h.queueMoves().length, 1);
  });
}

for (const [entry, replacementEnd] of [
  [{ ...exactEntry, status: 'downloading' }],
  [{ ...exactEntry, id: 'abcdefghijk.360' }],
  [exactEntry, 45.25],
  [exactEntry, 45.254],
  [exactEntry, 45.246],
  [exactEntry, 44],
]) {
  test(`unproven retained HLS EOF offers bounded Retry (${entry.id}, ${entry.status}, ${replacementEnd ?? 'no file'})`, async () => {
    let playback = growing;
    const h = await openGrowing({ entry, status: () => ({ playback }) });
    const old = h.video, edge = 45.25;
    metadata(old, edge);
    queue(h);
    if (entry === exactEntry) {
      playback = finished;
      await h.poll();
      assert.equal(h.video.src, ORIGIN + growingPath, 'cached status does not replace retained HLS');
    }
    reachEOF(old);
    await flush();
    const probe = h.elements.find(el => el.tagName === 'VIDEO' && el !== old);
    if (entry === exactEntry) {
      assert.ok(probe);
      metadata(probe, replacementEnd, 20);
    } else assert.equal(probe, undefined);
    h.elapse(10_001);
    assert.match(h.state.recoveryError.detail, /Retry/);
    assert.equal(h.state.recoveryPosition, edge);
    if (probe) assert.equal(probe.src, '');
    h.pagehide();
    assert.deepEqual(h.reports(), []);
    assert.equal(h.queueMoves().length, 0);
    if (!probe) {
      h.M.watch.leave();
      assert.deepEqual(h.reports(), []);
      assert.equal(h.queueMoves().length, 0);
      return;
    }

    const overlay = h.elements.find(el => el.props.class === 'pv-overlay');
    assert.equal(overlay.attributes.get('data-mode'), 'error');
    const retry = overlay.children.find(el => el.props.class === 'pv-ov-actions').children[0];
    assert.equal(retry.props.text, 'Retry');
    assert.equal(retry.hidden, false);
    retry.emit('click');
    await flush();
    const replacement = h.video;
    assert.notEqual(replacement, old);
    assert.equal(replacement.src, ORIGIN + finishedPath + '?token=TOKEN');
    queue(h);
    metadata(replacement, replacementEnd, 20);
    assert.deepEqual(replacement.assignments, []);
    assert.equal(replacement.paused, true, 'duration alone does not verify the replacement');
    h.pagehide();
    assert.deepEqual(h.reports(), []);
    replacement.seekable = range(replacementEnd === edge ? 45.246 : replacementEnd);
    replacement.emit('canplay');
    if (replacementEnd < edge) {
      assert.match(h.state.recoveryError.detail, /completed copy.*Retry/);
      assert.equal(h.state.recoveryPosition, edge);
      assert.equal(replacement.paused, true);
      assert.deepEqual(replacement.assignments, [], 'a shorter copy must not clamp the edge to its own EOF');
      h.pagehide();
      assert.deepEqual(h.reports(), []);
      assert.equal(h.queueMoves().length, 0);
      return;
    }
    if (replacementEnd > edge) {
      assert.deepEqual(replacement.assignments, [edge], 'a longer copy resumes at the exact edge');
      assert.equal(replacement.paused, true);
      h.pagehide();
      assert.deepEqual(h.reports(), []);
      seeked(replacement);
    } else {
      assert.deepEqual(replacement.assignments, [], 'a same-length copy starts from zero without seeking to EOF');
      assert.equal(replacement.currentTime, 0);
      replacement.emit('playing');
    }
    assert.equal(h.state.resumeDone, true);
    assert.equal(h.state.exactResume, null);
    assert.equal(replacement.paused, false);
    reachEOF(old);
    await flush();
    assert.deepEqual(h.reports().map(r => [r.ended, r.position_seconds]), [[undefined, replacementEnd > edge ? 45 : 0]]);
    assert.equal(h.queueMoves().length, 0, 'Retry must not advance from the retired HLS EOF');
    if (replacementEnd === edge) {
      reachEOF(replacement);
      await flush();
      assert.deepEqual(h.reports().filter(r => r.ended).map(r => r.position_seconds), [45]);
      assert.equal(h.queueMoves().length, 1, 'only a new EOF can advance');
    }
  });
}

for (const exactAvailable of [true, false]) {
  test(`EOF Retry selects the original completed copy when available (${exactAvailable})`, async () => {
    const higher = { ...finished, entry_id: 'abcdefghijk.1080', url_path: '/media/abcdefghijk.1080' };
    let playback = growing, entry = exactEntry;
    const h = await openGrowing({ entry: () => entry, status: () => ({ playback }) });
    const old = h.video, edge = 45.25;
    metadata(old, edge);
    reachEOF(old);
    await flush();
    h.elapse(10_001);
    assert.equal(h.state.recoveryPosition, edge);
    playback = higher;
    if (!exactAvailable) entry = { ...exactEntry, streamable: false };

    h.M.watch.retry();
    await flush();
    const replacement = h.video;
    queue(h);
    assert.notEqual(replacement, old);
    const path = exactAvailable ? finishedPath : higher.url_path;
    assert.equal(replacement.src, ORIGIN + path + '?token=TOKEN');
    await h.poll();
    assert.equal(replacement.src, ORIGIN + path + '?token=TOKEN');
    metadata(replacement, edge);
    if (exactAvailable) {
      assert.deepEqual(replacement.assignments, []);
      assert.equal(replacement.currentTime, 0);
      assert.equal(h.state.resumeDone, true);
      assert.equal(replacement.paused, false);
    } else {
      assert.deepEqual(replacement.assignments, [edge]);
      reachEOF(replacement);
      seeked(replacement);
      assert.equal(replacement.mediaOperations.includes('play'), false);
      assert.equal(h.state.resumeDone, false);
    }
    reachEOF(old);
    await flush();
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
  const mediaCount = h.elements.filter(el => el.tagName === 'VIDEO').length;
  resolve(exactEntry);
  await flush();
  assert.equal(h.elements.filter(el => el.tagName === 'VIDEO').length, mediaCount);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

async function openFinal(options = {}) {
  const h = watchHarness(undefined, { seed: false, nativeSeeks: true, status: { playback: finished },
    detail: { position_seconds: 0, entries: [] }, ...options });
  await flush();
  metadata(h.video, 60.6);
  queue(h);
  return h;
}

test('EOF before seeked is reported once after its exact manual assignment settles', async () => {
  const h = await openFinal();
  const { video } = h;
  video.time = 58;
  video.paused = true;
  h.state.playIntent = false;
  h.key('End');
  reachEOF(video);
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  seeked(video);
  assert.deepEqual(h.reports().map(r => [r.ended, r.position_seconds, r.duration_seconds]), [[true, 60, 61]]);
  await flush();
  assert.equal(h.queueMoves().length, 1);
  h.elapse(12_001);
  video.emit('ended');
  h.pagehide();
  assert.equal(h.reports().length, 1);
  assert.equal(h.queueMoves().length, 1);
  assert.ok(!h.state.recoveryError);
});

test('EOF before seeked is reported after the matching saved resume settles', async () => {
  const h = await openFinal({ status: { playback: { ...finished, duration_seconds: 100 } },
    detail: { position_seconds: 60.6, entries: [] } });
  assert.deepEqual(h.video.assignments, [60.6]);
  reachEOF(h.video);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  seeked(h.video);
  assert.deepEqual(h.reports().map(r => [r.ended, r.position_seconds, r.duration_seconds]), [[true, 60, 100]]);
  await flush();
  assert.equal(h.queueMoves().length, 1);
});

test('EOF from an earlier resume assignment is not promoted by its replacement at the same edge', async () => {
  const h = await openFinal({ status: { playback: { ...finished, duration_seconds: 100 } },
    detail: { position_seconds: 60.6, entries: [] } });
  reachEOF(h.video);
  h.video.seeking = false; // Native did not deliver seeked for the first assignment.
  h.advance(3001);
  assert.equal(h.state.resumePending.alreadyThere, true);
  h.video.emit('canplay'); // The replacement can settle at the same clock, without a new ended event.
  assert.equal(h.state.resumeDone, true);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  h.elapse(7000);
  assert.match(h.state.recoveryError.detail, /Retry/);
});

test('EOF for a superseded End cannot complete a newer End at the same edge', async () => {
  const h = await openFinal();
  h.key('End');
  reachEOF(h.video);
  const id = h.state.manualSeek.id;
  h.key('End');
  assert.notEqual(h.state.manualSeek.id, id);
  seeked(h.video);
  assert.equal(h.state.manualSeek, null);
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

test('a same-URL replacement cannot inherit native EOF or seeked from the retired element', async () => {
  const h = await openFinal({ status: { playback: { ...finished, duration_seconds: 100 } },
    detail: { position_seconds: 60.6, entries: [] } });
  const old = h.video, src = old.currentSrc;
  reachEOF(old);
  h.M.watch.retry();
  await flush();
  queue(h);
  assert.notEqual(h.video, old);
  metadata(h.video, 60.6);
  assert.equal(h.video.currentSrc, src);
  assert.equal(h.video.seeking, true);
  h.video.seeking = false;
  Object.assign(old, { currentSrc: src, readyState: 4, time: 60.6, ended: true });
  old.emit('ended');
  seeked(old);
  assert.equal(h.M.watch.state().resumeDone, false);
  assert.ok(!h.M.watch.state().endSignal);
  seeked(h.video);
  assert.equal(h.M.watch.state().resumeDone, true);
  assert.equal(h.reports().some(r => r.ended), false);
  assert.equal(h.queueMoves().length, 0);
});

test('EOF while End is queued cannot be confirmed by a later assignment of that seek', async () => {
  const h = await openFinal();
  h.video.seekable = range(40);
  h.key('End');
  reachEOF(h.video);
  assert.ok(h.state.manualSeek);
  assert.deepEqual(h.video.assignments, []);
  h.video.seekable = range(h.video.duration);
  h.video.emit('canplay');
  assert.equal(h.state.manualSeek, null);
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

test('the silent EOF watchdog respects the full pending manual seek deadline', async () => {
  const h = await openFinal();
  h.video.seekable = range(40);
  h.key('End');
  reachEOF(h.video);
  h.elapse(29_999);
  assert.ok(h.state.manualSeek);
  assert.ok(!h.state.recoveryError);
  h.elapse(1);
  assert.equal(h.state.manualSeek, null);
  assert.match(h.state.recoveryError.detail, /Retry/);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

for (const rollbackEOF of [false, true]) {
  test(`the assigned End and rollback deadlines survive silence (rollback EOF: ${rollbackEOF})`, async () => {
    const h = await openFinal();
    h.video.time = 24.375;
    h.key('End');
    reachEOF(h.video);
    h.elapse(11_999);
    assert.ok(h.state.manualSeek);
    assert.ok(!h.state.recoveryError);
    h.elapse(1);
    assert.equal(h.state.manualSeek, null);
    assert.equal(h.state.exactResume.target, 24.375);
    if (rollbackEOF) {
      metadata(h.video, 60.6);
      reachEOF(h.video);
      seeked(h.video, 60.6); // Failed rollback ended instead of decoding its target.
    }
    h.elapse(12_000);
    assert.equal(h.state.recoveryPosition, 24.375);
    assert.match(h.state.recoveryError.detail, /Retry/);
    assert.deepEqual(h.reports(), []);
    assert.equal(h.queueMoves().length, 0);
  });
}

test('an exact rollback cannot settle by finding a shorter replacement already at EOF', async () => {
  const h = await openFinal();
  h.video.time = 24.375;
  h.key('End');
  reachEOF(h.video);
  h.elapse(12_000);
  assert.equal(h.state.exactResume.target, 24.375);
  Object.assign(h.video, { time: 24.375, ended: true });
  metadata(h.video, 24.375);
  h.video.emit('ended');
  assert.equal(h.state.resumeDone, false);
  h.elapse(12_000);
  assert.equal(h.state.recoveryPosition, 24.375);
  assert.match(h.state.recoveryError.detail, /Retry/);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

test('a completed short copy fails a forward resume without clamping to EOF', async () => {
  const h = await openFinal({ detail: { position_seconds: 70.25, entries: [] } });
  h.pagehide();
  assert.match(h.state.recoveryError.detail, /completed copy.*Retry/);
  assert.equal(h.state.recoveryPosition, 70.25);
  assert.deepEqual(h.video.assignments, []);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

test('an owned completed compatibility window that falls short reprepares at the original resume point', async () => {
  const playback = { ...hls('/h/TOKEN/' + entryId + '.local.1/index.m3u8'), entry_id: entryId,
    state: 'cached', local: true, job_id: 1, generation: 1, offset_seconds: 20,
    prepared_until: 65, window_complete: true, duration_seconds: 100 };
  const h = watchHarness(undefined, { seed: false, nativeHls: true, nativeSeeks: true, status: { playback },
    detail: { position_seconds: 70.25, entries: [] } });
  await flush();
  queue(h);
  assert.equal(h.video.src, ORIGIN + playback.url_path);
  metadata(h.video, 45);
  await flush();
  const request = h.calls.find(call => call.method === 'POST' && call.url.startsWith('/api/entries/' + entryId + '/playback?'));
  assert.equal(new URL(request.url, ORIGIN).searchParams.get('position'), '70.25');
  assert.ok(!h.state.recoveryError);
  assert.deepEqual(h.video.assignments, []);
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
});

const savedResume = 70.25;
async function openShortHlsAtEOF() {
  let opening = true;
  const h = await openGrowing({ detail: { position_seconds: savedResume, entries: [] }, entry: exactEntry,
    status: () => ({ playback: opening ? growing : finished }) });
  opening = false;
  metadata(h.video, 45);
  queue(h);
  await h.poll();
  assert.equal(h.state.status.playback, finished);
  reachEOF(h.video);
  h.elapse(9_999);
  assert.ok(!h.state.recoveryError);
  assert.equal(h.state.resumeDone, false);
  assert.ok(h.state.endSignal);
  assert.equal(h.calls.some(call => call.url.startsWith('/api/entries/')), false);
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  return h;
}

test('retained HLS can reach the saved resume point before the EOF deadline', async () => {
  const h = await openShortHlsAtEOF();
  h.video.ended = false;
  metadata(h.video, 90);
  assert.deepEqual(h.video.assignments, [savedResume]);
  seeked(h.video);
  assert.equal(h.state.endSignal, null);
  assert.equal(h.state.resumeDone, true);
  assert.deepEqual(h.reports().map(r => [r.ended, r.position_seconds]), [[undefined, 70]]);
});

test('retained HLS that never reaches the saved resume point offers Retry at that point', async () => {
  const h = await openShortHlsAtEOF();
  const old = h.video;
  h.elapse(1);
  assert.equal(h.state.endSignal, null);
  assert.equal(h.state.resumeDone, false);
  assert.equal(h.state.recoveryPosition, savedResume);
  assert.deepEqual(old.assignments, []);
  old.emit('ended');
  assert.equal(h.state.endSignal, null);
  assert.equal(h.state.recoveryPosition, savedResume);
  const overlay = h.elements.find(el => el.props.class === 'pv-overlay');
  assert.equal(overlay.attributes.get('data-mode'), 'error');
  const retry = overlay.children.find(el => el.props.class === 'pv-ov-actions').children[0];
  assert.equal(retry.props.text, 'Retry');
  assert.equal(retry.hidden, false);
  h.pagehide();
  retry.emit('click');
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  assert.equal(h.state.exactResume.target, savedResume);
  await flush();
  assert.notEqual(h.video, old);
  assert.equal(h.video.src, ORIGIN + finishedPath + '?token=TOKEN');
  metadata(h.video, 90);
  assert.deepEqual(h.video.assignments, [savedResume]);
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  seeked(h.video);
  assert.deepEqual(h.reports().map(r => [r.ended, r.position_seconds]), [[undefined, 70]]);
  assert.equal(h.queueMoves().length, 0);
});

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
  const reopened = h.video;
  metadata(reopened, 60.6);
  assert.equal(reopened.currentTime, 24.375);
  seeked(reopened, 24); // Native engine clamped/rounded to the wrong position.
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.queueMoves().length, 0);
  h.advance(3001);
  assert.equal(reopened.currentTime, 24.375);
  seeked(reopened);
  assert.equal(h.state.exactResume, null);
  assert.equal(reopened.paused, true, 'rollback preserves pause intent');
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
  await flush(); // The confirmed manual seek may already have reported progress.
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
  await flush();
  assert.equal(h.queueMoves().length, 2);
  assert.deepEqual(h.reports().filter(r => r.ended).map(r => [r.position_seconds, r.duration_seconds]), [[60, 61], [60, 61]]);
  const again = h.reports().length;
  h.M.watch.leave();
  assert.equal(h.reports().length, again);
});

function deferred() {
  let resolve, reject;
  const promise = new Promise((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}
function deferredIngests() {
  const writes = [];
  return { writes, request(_method, url) {
    if (url !== '/api/ingest/playback') return undefined;
    const write = deferred();
    writes.push(write);
    return write.promise;
  } };
}
const positions = h => h.reports().map(r => [!!r.ended, r.position_seconds, r.duration_seconds]);

test('terminal ingest waits for earlier progress and advances exactly once after acceptance', async () => {
  const ingest = deferredIngests();
  const h = await openFinal(ingest);
  h.video.time = 18.75;
  h.video.emit('playing');
  h.video.time = 28.5;
  h.reporterTick();
  h.video.time = 33.25;
  h.reporterTick();
  reachEOF(h.video);
  h.video.emit('ended');
  h.pagehide();
  assert.deepEqual(positions(h), [[false, 18, 61]]);
  assert.equal(h.queueMoves().length, 0);
  ingest.writes[0].resolve({ ok: true });
  await flush();
  assert.deepEqual(positions(h), [[false, 18, 61], [false, 33, 61]]);
  ingest.writes[1].resolve({ ok: true });
  await flush();
  assert.deepEqual(positions(h), [[false, 18, 61], [false, 33, 61], [true, 60, 61]]);
  assert.ok(h.ingests().every(call => call.opts.keepalive === true));
  assert.equal(h.queueMoves().length, 0, 'sending EOF is not acceptance');
  ingest.writes[2].resolve({ ok: true });
  await flush();
  h.video.emit('ended');
  h.pagehide();
  assert.equal(h.reports().length, 3);
  assert.equal(h.queueMoves().length, 1);
  assert.equal(h.queueMoves()[0].args.video_id, 'nextvideo00');
});

test('replay progress waits for EOF even after native confirmation and cancels that EOF auto-advance', async () => {
  const ingest = deferredIngests();
  const h = await openFinal(ingest);
  reachEOF(h.video);
  h.key('k');
  h.pagehide();
  seeked(h.video);
  assert.equal(h.video.paused, false);
  assert.deepEqual(positions(h), [[true, 60, 61]]);
  ingest.writes[0].resolve({ ok: true });
  await flush();
  assert.deepEqual(positions(h), [[true, 60, 61], [false, 0, 61]]);
  assert.equal(h.queueMoves().length, 0);
  reachEOF(h.video);
  assert.equal(h.reports().length, 2);
  ingest.writes[1].resolve({ ok: true });
  await flush();
  assert.deepEqual(positions(h), [[true, 60, 61], [false, 0, 61], [true, 60, 61]]);
  ingest.writes[2].resolve({ ok: true });
  await flush();
  assert.equal(h.queueMoves().length, 1);
});

test('a rejected progress write does not block EOF, and a rejected EOF neither advances nor blocks replay', async () => {
  const ingest = deferredIngests();
  const h = await openFinal(ingest);
  h.pagehide();
  reachEOF(h.video);
  ingest.writes[0].reject(new Error('offline'));
  await flush();
  assert.deepEqual(positions(h), [[false, 0, 61], [true, 60, 61]]);
  ingest.writes[1].reject(new Error('server rejected EOF'));
  await flush();
  const notice = h.elements.find(el => el.props.class === 'pn-notice');
  assert.match(notice.textContent, /Could not confirm/);
  h.video.emit('ended');
  h.pagehide();
  assert.equal(h.reports().length, 2, 'failure does not send duplicate terminal or active EOF');
  assert.equal(h.queueMoves().length, 0);
  h.key('k');
  seeked(h.video);
  assert.deepEqual(positions(h), [[false, 0, 61], [true, 60, 61], [false, 0, 61]]);
  ingest.writes[2].resolve({ ok: true });
  await flush();
  assert.equal(h.queueMoves().length, 0);
});

test('a previous watch of the same video cannot advance the new queue or race its progress', async () => {
  const ingest = deferredIngests();
  const h = await openFinal(ingest);
  h.pagehide();
  reachEOF(h.video);
  h.M.watch.leave();
  h.M.watch.sync(h.M.tabs.list[0]);
  await flush();
  metadata(h.video, 60.6);
  queue(h);
  h.video.time = 5.25;
  h.pagehide();
  assert.deepEqual(positions(h), [[false, 0, 61]]);
  ingest.writes[0].resolve({ ok: true });
  await flush();
  assert.deepEqual(positions(h), [[false, 0, 61], [true, 60, 61]]);
  ingest.writes[1].resolve({ ok: true });
  await flush();
  assert.deepEqual(positions(h), [[false, 0, 61], [true, 60, 61], [false, 5, 61]]);
  assert.equal(h.queueMoves().length, 0);
  ingest.writes[2].resolve({ ok: true });
  await flush();
});

test('a queue handoff on a reused same-video player invalidates pending EOF navigation', async () => {
  const ingest = deferredIngests();
  const h = await openFinal(ingest);
  const owner = h.state;
  const tab = { ...h.M.tabs.list[0], id: 2 };
  h.M.tabs.list.push(tab);
  reachEOF(h.video);
  h.M.watch.sync(tab);
  h.M.watch.sync(h.M.tabs.list[0]);
  assert.equal(h.state, owner, 'the player survives the tab handoff');
  assert.equal(h.state.queue, null, 'the handoff does not carry the old queue with it');
  queue(h);
  ingest.writes[0].resolve({ ok: true });
  await flush();
  assert.equal(h.queueMoves().length, 0);
});

test('manual queue navigation takes priority over an in-flight terminal response', async () => {
  const ingest = deferredIngests();
  const opening = deferred();
  const h = await openFinal({ ...ingest, invoke: cmd => cmd === 'tab_open_video' ? opening.promise : undefined });
  reachEOF(h.video);
  h.key('N', { shiftKey: true });
  assert.equal(h.queueMoves().length, 1);
  ingest.writes[0].resolve({ ok: true });
  await flush();
  assert.equal(h.queueMoves().length, 1);
  opening.resolve();
  await flush();
});

const detailAt = (title, entries = []) => ({ meta: { title }, entries, position_seconds: 0 });
const copy = { id: 'abcdefghijk.360', status: 'complete', ext: 'mp4', media_url: '/media/abcdefghijk.360' };
function selectCopy(h) {
  const select = h.elements.find(el => el.props['aria-label'] === 'Playback source');
  select.value = copy.id;
  select.emit('change');
}
test('explicitly selecting a same-length cached copy at confirmed EOF starts from zero', async () => {
  const ingest = deferredIngests();
  const h = await openFinal({ ...ingest, detail: detailAt('with another copy', [copy]) });
  h.state.playIntent = false;
  reachEOF(h.video);
  const old = h.video;
  selectCopy(h);
  assert.notEqual(h.video, old);
  assert.equal(h.state.playbackEntry, copy.id);
  assert.equal(h.state.exactResume.target, 0);
  h.video.time = 2; // The new attachment did not initially land at zero.
  metadata(h.video, 60.6);
  assert.deepEqual(h.video.assignments, [0]);
  assert.equal(h.video.paused, true, 'do not start playback from an unverified assignment');
  seeked(h.video);
  assert.equal(h.state.exactResume, null);
  assert.equal(h.video.paused, false);
  assert.deepEqual(positions(h), [[true, 60, 61]]);
  ingest.writes[0].resolve({ ok: true });
  await flush();
  assert.deepEqual(positions(h), [[true, 60, 61], [false, 0, 61]]);
  assert.equal(h.queueMoves().length, 0, 'old attachment cannot auto-advance');
  ingest.writes[1].resolve({ ok: true });
  await flush();
});

const compatibility = { ...hls('/h/TOKEN/' + entryId + '.local.1/index.m3u8'), entry_id: entryId,
  local: true, job_id: 1, generation: 1, state: 'cached', window_complete: true,
  offset_seconds: 20, prepared_until: 65, duration_seconds: 100 };

test('newest detail wins within a source and failures/successes cannot cross a copy selection', async () => {
  const requests = [];
  let count = 0;
  const h = watchHarness(undefined, { seed: false,
    detail: () => { const d = deferred(); requests.push(d); return d.promise; },
    status: method => ({ playback: growing, meta_state: 'ready', comments_count: method === 'POST' ? 0 : ++count }) });
  await flush();
  assert.equal(requests.length, 2);
  requests[1].resolve(detailAt('newest', [copy]));
  requests[0].resolve(detailAt('old initial'));
  await flush();
  assert.equal(h.state.detail.meta.title, 'newest');
  await h.poll();
  await h.poll();
  assert.equal(requests.length, 4);
  selectCopy(h);
  assert.equal(h.state.playbackEntry, copy.id);
  requests[3].reject(new Error('old source failed'));
  requests[2].resolve(detailAt('old source succeeded'));
  await flush();
  assert.equal(h.state.detail.meta.title, 'newest');
  assert.equal(h.state.detailFailed, false);
  assert.equal(requests.length, 5);
  requests[4].resolve(detailAt('selected copy', [copy]));
  await flush();
  assert.equal(h.state.detail.meta.title, 'selected copy');
  assert.equal(h.state.playbackEntry, copy.id);
});

test('initial detail transport failure retries with settled playback and replaces fallback position', async () => {
  let tries = 0, metadataReady = false;
  const h = watchHarness(undefined, { seed: false, nativeSeeks: true,
    detail: () => ++tries <= 3 ? Promise.reject(new Error('detail unavailable')) : { ...detailAt('recovered'), position_seconds: 18.5 },
    status: () => ({ playback: finished, meta_state: metadataReady ? 'ready' : 'loading' }) });
  await flush();
  metadata(h.video, 60);
  assert.equal(h.state.resumeFromFallback, true);
  h.pagehide();
  assert.deepEqual(h.reports(), []);
  h.elapse(250); await flush();
  h.elapse(500); await flush();
  assert.equal(tries, 3);
  assert.equal(h.state.commentsRetryAction, 'detail');
  metadataReady = true;
  for (let i = 0; i < 4 && !h.state.detail; i++) { await h.poll(); await flush(); }
  assert.equal(tries, 4);
  assert.equal(h.state.detail.meta.title, 'recovered');
  assert.equal(h.state.detailFailed, false);
  assert.deepEqual(h.video.assignments, [18.5]);
  seeked(h.video);
  assert.equal(h.reports().at(-1).position_seconds, 18);
});

test('a recovered detail read preserves Retry for a failed background fetch', async () => {
  let reads = 0;
  const h = watchHarness(undefined, { seed: false,
    detail: () => ++reads <= 3 ? Promise.reject(new Error('unavailable')) : detailAt('recovered'),
    status: { playback: finished, meta_state: 'loading', comments_failed: true } });
  await flush();
  h.elapse(250); await flush();
  h.elapse(500); await flush();
  assert.equal(h.state.commentsRetryAction, 'detail');
  h.elements.find(el => el.props.text === 'Retry' && el.props['aria-label'] === 'Retry comments').emit('click');
  await flush();
  assert.equal(h.state.detail.meta.title, 'recovered');
  assert.equal(h.state.commentsRetryAction, 'refresh');
});

test('foreign Watch metadata is independent of playback and policy, including while comments are busy', async () => {
  let pollStatus, localStatus = compatibility, details = 0;
  const comments = deferred(), afterComments = deferred();
  const detail = { ...detailAt('detail'), position_seconds: 20 };
  let holdDetail = false;
  const policy = { action: 'delete', completion_percent: 95 };
  const h = watchHarness(undefined, { seed: false, nativeHls: true,
    detail: () => { details++; return holdDetail ? afterComments.promise : detail; },
    status: method => method === 'POST' ? { playback: compatibility, completion_policy: policy, meta_state: 'loading', has_more_comments: true } : pollStatus,
    request: (method, url) => url.endsWith('/playback') ? localStatus : url.includes('/comments/more') ? comments.promise : undefined });
  await flush();
  const more = h.elements.find(el => el.props.text === 'Load more comments');
  more.emit('click');
  more.emit('click');
  const foreign = { ...compatibility, job_id: 7, generation: 3, state: 'error', prepared_until: 1000 };
  pollStatus = { playback: foreign, comments_loading: true, completion_policy: { action: 'keep' }, meta_state: 'ready', comments_count: 7, comments_failed: false, has_more_comments: false };
  await h.poll();
  await flush();
  assert.equal(h.state.status.playback, compatibility, 'matching per-entry playback still wins');
  assert.equal(h.state.completionPolicy, policy);
  assert.equal(h.state.metadataStatus.comments_count, 7);
  assert.equal('playback' in h.state.metadataStatus, false);
  assert.equal('completion_policy' in h.state.metadataStatus, false);
  assert.equal(details, 2);
  assert.equal(more.disabled, true);
  assert.equal(more.hidden, false);
  assert.equal(h.calls.filter(c => c.url.endsWith('/comments/more')).length, 1);
  localStatus = foreign;
  holdDetail = true;
  comments.resolve({ ok: true, stored: 7, has_more: true });
  await flush();
  assert.equal(more.hidden, false);
  await h.poll();
  assert.equal(h.state.status.playback, compatibility, 'foreign compatibility status is rejected');
  assert.equal(h.state.error, null);
  assert.equal(more.hidden, false, 'status cannot change the control while a comment action is pending');
  afterComments.resolve(detailAt('refreshed'));
  await flush();
  assert.equal(h.state.commentsBusy, false);
  assert.equal(more.disabled, false);
  assert.equal(more.hidden, true, 'apply the latest independent status after the busy period');
});

test('pagination preserves a failed manual refresh and retries malformed detail by GET', async () => {
  const path = '/api/video/abcdefghijk';
  let malformed = false, didRefresh = false, rejectMore = true, loseMore = false;
  const cached = { has_more_comments: true, video_id: 'abcdefghijk', ...detailAt('cached'), comments: { comments: [{ id: 'cached', text: 'Readable cached comment' }] } };
  const h = watchHarness(undefined, { seed: false,
    status: { playback: growing, meta_state: 'loading', has_more_comments: true },
    request: (method, url) => {
      if (method === 'GET' && url === path) return malformed ? { ...cached, comments: { comments: [{}] } } : cached;
      if (url === path + '/comments/more?refresh=1') return didRefresh
        ? { ok: true, stored: 0, has_more: true } : Promise.reject(Object.assign(new Error('Unavailable'), { status: 502 }));
      if (url === path + '/comments/more') return rejectMore
        ? Promise.reject(Object.assign(new Error('Conflict'), { status: 409 })) : loseMore ? Promise.reject(new Error('Response lost')) : { ok: true, stored: 2, has_more: true };
    } });
  await flush();
  const more = h.elements.find(el => el.props.text === 'Load more comments');
  const retry = h.elements.find(el => el.props['aria-label'] === 'Retry comments');
  h.elements.find(el => el.props.text === 'Refresh comments').emit('click');
  await flush();
  h.elapse(250); await flush();
  h.elapse(500); await flush();
  assert.equal(h.state.commentsRetryAction, 'refresh');
  more.emit('click');
  await flush();
  assert.equal(h.state.commentsRetryAction, 'refresh', 'a definitive pagination rejection preserves manual refresh');
  rejectMore = false;
  malformed = true;
  more.emit('click');
  await flush();
  h.elapse(250); await flush();
  h.elapse(500); await flush();
  assert.equal(h.state.detail, cached);
  const list = h.elements.find(el => el.props.class === 'comments');
  assert.deepEqual(list.children.map(row => row.textContent), ['Readable cached comment']);
  assert.equal(h.state.commentsRetryAction, 'detail');
  malformed = false;
  retry.emit('click');
  await flush();
  assert.equal(h.state.commentsRetryAction, 'refresh');
  assert.equal(h.calls.filter(c => c.method === 'POST' && c.url === path + '/comments/more').length, 2);
  loseMore = true;
  more.emit('click');
  await flush();
  assert.equal(h.state.commentsRetryReason, 'pagination_unconfirmed');
  assert.equal(more.hidden, true);
  retry.emit('click');
  await flush();
  assert.equal(h.state.commentsRetryAction, 'refresh');
  assert.equal(more.hidden, false);
  assert.equal(h.calls.filter(c => c.method === 'POST' && c.url === path + '/comments/more').length, 3);
  didRefresh = true;
  retry.emit('click');
  await flush();
  assert.equal(h.state.commentsRetryAction, null);
});

test('Retry after an ambiguous pagination POST reconciles without replaying it', async () => {
  const mutation = deferred();
  let details = 0;
  const h = watchHarness(undefined, { seed: false,
    detail: () => { details++; return { ...detailAt('reconciled'), has_more_comments: details === 1 }; },
    status: { playback: growing, meta_state: 'loading', has_more_comments: true },
    request: (_method, url) => url.endsWith('/comments/more') ? mutation.promise : undefined });
  await flush();
  h.elements.find(el => el.props.text === 'Load more comments').emit('click');
  mutation.reject(new Error('response lost after commit'));
  await flush();
  assert.equal(h.state.commentsRetryAction, 'detail');
  const more = h.elements.find(el => el.props.text === 'Load more comments');
  assert.equal(more.hidden, true);
  more.emit('click');
  assert.equal(h.calls.filter(c => c.url.endsWith('/comments/more')).length, 1);
  h.elements.find(el => el.props.text === 'Retry' && el.props['aria-label'] === 'Retry comments').emit('click');
  await flush();
  assert.equal(h.calls.filter(c => c.url.endsWith('/comments/more')).length, 1);
  assert.ok(details >= 2);
  assert.equal(h.elements.find(el => el.props.text === 'Load more comments').hidden, true);
});

test('a pagination response without a cursor keeps mutations blocked until reconciliation', async () => {
  let details = 0;
  const h = watchHarness(undefined, { seed: false,
    detail: () => ({ ...detailAt('fixture'), has_more_comments: [true, null, false][Math.min(details++, 2)] }),
    status: { playback: growing, meta_state: 'loading', has_more_comments: true },
    request: (_method, url) => url.includes('/comments/more') ? Promise.resolve({ ok: true }) : undefined });
  await flush();
  const retry = h.elements.find(el => el.props.text === 'Retry' && el.props['aria-label'] === 'Retry comments');
  h.elements.find(el => el.props.text === 'Load more comments').emit('click');
  await flush();
  retry.emit('click');
  await flush();
  assert.equal(h.state.commentsRetryReason, 'pagination_unconfirmed');
  h.elements.find(el => el.props.text === 'Load more comments').emit('click');
  assert.equal(h.calls.filter(c => c.url.includes('/comments/more')).length, 1);
  retry.emit('click');
  await flush();
  assert.equal(h.state.commentsRetryAction, null);
  assert.equal(h.state.metadataStatus.has_more_comments, false);
});

for (const resetBeforeAck of [true, false]) {
  test(`playback Retry reconciles pagination when reset ${resetBeforeAck ? 'before ack' : 'during the follow-up read'}`, async () => {
    const post = deferred();
    let details = 0;
    const h = watchHarness(undefined, { seed: false,
      detail: () => {
        const n = details++;
        if (!resetBeforeAck && n === 1) return new Promise(() => {});
        return { ...detailAt('fixture'), has_more_comments: n === 0 ? true : n >= 3 ? false : null };
      },
      status: { playback: growing, meta_state: 'loading', has_more_comments: true },
      request: (_method, url) => url.includes('/comments/more') ? post.promise : undefined });
    await flush();
    const more = h.elements.find(el => el.props.text === 'Load more comments');
    const refresh = h.elements.find(el => el.props.text === 'Refresh comments');
    const retry = h.elements.find(el => el.props['aria-label'] === 'Retry comments');
    more.emit('click');
    if (!resetBeforeAck) { post.resolve({ ok: true, has_more: false }); await flush(); }
    h.M.watch.retry();
    await flush();
    if (resetBeforeAck) { post.resolve({ ok: true, has_more: false }); await flush(); }
    assert.equal(h.state.commentsRetryReason, 'pagination_unconfirmed');
    assert.equal(refresh.disabled, true);
    more.emit('click');
    refresh.emit('click');
    assert.equal(h.calls.filter(c => c.url.includes('/comments/more')).length, 1);
    retry.emit('click');
    await flush();
    assert.equal(more.hidden, true);
    assert.equal(refresh.disabled, false);
    assert.equal(h.calls.filter(c => c.url.includes('/comments/more')).length, 1);
  });
}

for (const rejectRecheck of [false, true]) test(`a stale Watch poll requires a fresh cursor read (initial recheck rejected: ${rejectRecheck})`, async () => {
  const oldPoll = deferred(), mutation = deferred(), refreshed = deferred();
  let reads = 0, detailReads = 0;
  const h = watchHarness(undefined, { seed: false, nativeHls: true,
    status: method => method === 'POST' ? { playback: growing, meta_state: 'loading', has_more_comments: true }
      : ++reads === 1 ? oldPoll.promise : rejectRecheck && reads <= 4 ? (reads === 3 ? {} : Promise.reject(new Error('Unavailable'))) : { playback: growing, meta_state: 'ready', comments_count: 7, comments_failed: false, has_more_comments: false },
    detail: () => ++detailReads === 1 ? detailAt('initial') : refreshed.promise,
    request: (_method, url) => url.endsWith('/comments/more') ? mutation.promise : undefined });
  await flush();
  const more = h.elements.find(el => el.props.text === 'Load more comments');
  const pending = h.poll();
  more.emit('click');
  mutation.resolve({ ok: true, stored: 7, has_more: true });
  await flush();
  oldPoll.resolve({ playback: growing, meta_state: 'ready', comments_count: 7, comments_failed: true, has_more_comments: false });
  await pending;
  assert.equal(h.state.metadataStatus.comments_count, 7, 'unrelated metadata is still applied');
  assert.notEqual(h.state.metadataStatus.comments_failed, true, 'pre-mutation failure is stale');
  assert.equal(h.state.commentsStatusRecheck, true, 'discarded failure requires a fresh poll');
  assert.equal(h.state.commentsRetryAction, null);
  refreshed.resolve({ ...detailAt('refreshed'), has_more_comments: false });
  await flush();
  assert.equal(h.state.commentsBusy, false);
  assert.equal(h.state.metadataStatus.has_more_comments, true);
  assert.equal(more.hidden, false);
  if (rejectRecheck) {
    await h.poll();
    assert.equal(h.state.commentsStatusRecheck, true);
    await h.poll();
    await h.poll();
    assert.equal(h.state.commentsRetryAction, 'status');
    more.emit('click');
    await flush();
    assert.equal(h.state.commentsRetryAction, 'status', 'another pagination cannot discard unresolved status');
    h.elements.find(el => el.props['aria-label'] === 'Retry comments').emit('click');
  }
  await h.poll();
  assert.equal(h.calls.filter(c => c.url.endsWith('/comments/more')).length, rejectRecheck ? 2 : 1);
  assert.equal(more.hidden, true, 'status requested after the mutation remains authoritative');
  assert.equal(h.state.commentsStatusRecheck, false);
});

test('an attached completed window keeps polling while matching status is unready', async () => {
  let playback = compatibility;
  const h = watchHarness(undefined, { seed: false, nativeHls: true,
    detail: { ...detailAt('fixture'), position_seconds: 20 },
    status: method => ({ playback: compatibility, meta_state: method === 'POST' ? 'loading' : 'ready' }),
    request: (_method, url) => url.endsWith('/playback') ? playback : undefined });
  await flush();
  metadata(h.video, 45);
  queue(h);
  const attached = h.video;
  playback = { ...compatibility, ready: false };
  await h.poll();
  reachEOF(attached);
  assert.ok(h.state.endSignal);
  assert.equal(h.reports().some(r => r.ended), false);
  assert.equal(h.queueMoves().length, 0);
  playback = compatibility;
  await h.poll();
  assert.equal(h.video, attached);
  await flush();
  assert.equal(h.queueMoves().length, 1);
  assert.deepEqual(h.reports().filter(r => r.ended).map(r => r.position_seconds), [65]);
});

test('a debounced compatibility seek waits if ownership changes before preparation', async () => {
  const initial = { ...compatibility, state: 'streaming', window_complete: false };
  let playback = { ...initial, generation: 2 };
  const h = watchHarness(undefined, { seed: false, nativeHls: true,
    detail: { ...detailAt('fixture'), position_seconds: 20 }, status: { playback: initial, meta_state: 'loading' },
    request: (method, url) => {
      if (method === 'GET' && url.endsWith('/playback')) return playback;
      if (method === 'POST' && url.includes('/playback?')) return new Promise(() => {});
    } });
  await flush();
  metadata(h.video, 45);
  h.elapse(500); // The next Watch poll is due before the seek's 250 ms debounce.
  h.key('End');
  assert.equal(h.state.manualSeek.preparing, true);
  await h.poll();
  h.elapse(50);
  const preparations = () => h.calls.filter(c => c.method === 'POST' && c.url.includes('/playback?'));
  assert.equal(preparations().length, 0);
  assert.equal(h.state.manualSeek.waitReason, 'window_not_owned');
  playback = initial;
  await h.poll();
  h.elapse(250);
  await flush();
  assert.equal(preparations().length, 1);
  assert.equal(new URL(preparations()[0].url, ORIGIN).searchParams.get('position'), '100');
});

test('ownership loss stays lost through transport errors and at most six metadata-only GET attempts', async () => {
  let reads = 0;
  const h = watchHarness(undefined, { seed: false, nativeHls: true,
    detail: { ...detailAt('detail'), position_seconds: 20 },
    status: method => method === 'POST' ? { playback: compatibility, meta_state: 'loading' }
      : ++reads === 1 ? { playback: compatibility, meta_state: 'loading' } : Promise.reject(new Error('offline')),
    request: (_method, url) => url.endsWith('/playback') ? { ...compatibility, generation: 2 } : undefined });
  await flush();
  for (let i = 0; i < 3; i++) await h.poll();
  assert.equal(h.state.windowOwnershipLost, true);
  const before = reads;
  for (let i = 0; i < 6; i++) await h.poll();
  assert.equal(reads - before, 6);
  assert.equal(h.state.pollTimer, null);
  assert.equal(h.calls.filter(c => c.url.endsWith('/playback')).length, 1);
});

function fakeHls() {
  const instances = [];
  class Hls {
    static Events = { MEDIA_ATTACHED: 'attached', MEDIA_DETACHING: 'detaching', ERROR: 'error' };
    static isSupported() { return true; }
    constructor() {
      instances.push(this);
      this.listeners = new Map();
      // hls.js installs its buffer controller before the app can register.
      this.on('detaching', () => this.media?.load());
    }
    on(type, cb) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(cb);
    }
    emit(type, data) { for (const cb of this.listeners.get(type) || []) cb(type, data); }
    trigger(type, data) { this.emit(type, data); }
    loadSource(url) { this.url = url; }
    attachMedia(media) {
      this.media = media;
      media.append({ tagName: 'SOURCE', src: 'blob:managed-media' });
    }
    attached(media = this.media) { this.emit('attached', { media, mediaSource: { readyState: 'open' } }); }
    destroy() { this.trigger('detaching'); this.destroyed = true; }
  }
  return { Hls, instances };
}

test('mock hlsjs opt-in takes precedence over native HLS without changing default engine selection', async () => {
  for (const [isMock, mockHlsJs, nativeHls, expected] of [
    [true, true, true, 'hls.js'],
    [false, true, true, 'native HLS'],
    [true, false, true, 'native HLS'],
    [true, false, false, 'mock'],
  ]) {
    const { Hls, instances } = fakeHls();
    const h = watchHarness(undefined, { seed: false, nativeHls, isMock, mockHlsJs, Hls,
      status: { playback: growing } });
    await flush();
    assert.equal(h.state.engine, expected);
    assert.equal(instances.length, expected === 'hls.js' ? 1 : 0);
    assert.equal(instances[0]?.url ?? h.video.src, ORIGIN + growingPath);
  }
});

test('delayed hls.js waits out a mismatch and matching unready, then needs exact MEDIA_ATTACHED evidence', async () => {
  const { Hls, instances } = fakeHls();
  let local = { ...compatibility, generation: 2 };
  const h = watchHarness(undefined, { seed: false, nativeSeeks: true,
    detail: { ...detailAt('fixture'), position_seconds: 31.5 },
    status: { playback: compatibility, meta_state: 'loading' },
    request: (_method, url) => url.endsWith('/playback') ? local : undefined });
  await flush();
  await h.poll();
  const script = h.elements.find(el => el.tagName === 'SCRIPT');
  assert.ok(script);
  h.window.Hls = Hls;
  script.onload();
  await flush();
  assert.equal(instances.length, 0);
  local = { ...compatibility, ready: false };
  await h.poll();
  assert.equal(instances.length, 0);
  local = compatibility;
  await h.poll();
  assert.equal(instances.length, 1);
  const [engine] = instances;
  assert.equal(engine.url, ORIGIN + compatibility.url_path);
  Object.assign(h.video, { currentSrc: 'blob:managed-media', readyState: 4, duration: 45, seekable: range(45) });
  h.video.emit('loadedmetadata');
  engine.attached({});
  assert.deepEqual(h.video.assignments, []);
  engine.attached();
  assert.deepEqual(h.video.assignments, [11.5]);
  seeked(h.video);
  assert.equal(h.state.resumeDone, true);
});

test('internal Hls detach retires native evidence synchronously and callbacks cannot follow Retry', async () => {
  const { Hls, instances } = fakeHls();
  const h = watchHarness(undefined, { seed: false, Hls, nativeSeeks: true,
    detail: { ...detailAt('fixture'), position_seconds: 20 }, status: { playback: compatibility, meta_state: 'loading' } });
  await flush();
  const [oldEngine] = instances, old = h.video;
  oldEngine.attached();
  Object.assign(old, { currentSrc: 'blob:managed-media', readyState: 4, duration: 45, seekable: range(45) });
  old.emit('loadedmetadata');
  queue(h);
  assert.equal(h.state.resumeDone, true);
  old.time = 11.375;
  oldEngine.trigger('detaching');
  assert.equal(old.currentTime, 0, 'earlier internal listener resets the native clock');
  Object.assign(old, { currentSrc: 'blob:managed-media', readyState: 4 });
  reachEOF(old);
  oldEngine.attached();
  assert.equal(h.state.endSignal, null);
  await flush();
  assert.notEqual(old, h.video);
  assert.match(h.state.recoveryError.detail, /Retry/);
  assert.equal(h.state.recoveryPosition, 31.375, 'capture original time before teardown');
  assert.equal(oldEngine.destroyed, true);
  h.M.watch.retry();
  await flush();
  assert.equal(instances.length, 2);
  assert.equal(instances[1].url, oldEngine.url);
  assert.equal(h.state.exactResume.target, 31.375);
  oldEngine.emit('error', { fatal: true });
  oldEngine.attached();
  old.emit('seeked');
  old.emit('ended');
  assert.equal(h.state.mediaError, null);
  assert.equal(h.state.resumeDone, false);
  const restored = h.video;
  instances[1].attached();
  Object.assign(restored, { currentSrc: 'blob:managed-media', readyState: 4, duration: 45, seekable: range(45) });
  restored.emit('loadedmetadata');
  assert.deepEqual(restored.assignments, [11.375]);
  assert.equal(restored.paused, true);
  seeked(restored);
  assert.equal(h.state.resumeDone, true);
  assert.equal(restored.paused, false);
  assert.deepEqual(positions(h), [[false, 31, 100]]);
  assert.equal(h.queueMoves().length, 0);
});

for (const mismatch of [{ entry_id: copy.id }, { job_id: 2 }, { generation: 2 }]) {
  test(`compatibility EOF needs matching ${Object.keys(mismatch)[0]} and a live native endpoint`, async () => {
    let playback = compatibility;
    const h = watchHarness(undefined, { seed: false, nativeHls: true,
      detail: { ...detailAt('fixture'), position_seconds: 20 }, status: { playback: compatibility, meta_state: 'loading' },
      request: (_method, url) => url.endsWith('/playback') ? playback : undefined });
    await flush();
    metadata(h.video, 45, 44);
    queue(h);
    playback = { ...compatibility, ...mismatch };
    await h.poll();
    reachEOF(h.video);
    assert.equal(h.queueMoves().length, 0);
    h.video.seekable = range(45);
    h.video.emit('progress');
    h.video.emit('timeupdate');
    assert.equal(h.queueMoves().length, 0, 'native extent alone does not establish ownership');
    h.video.readyState = 0;
    playback = compatibility;
    await h.poll();
    assert.ok(h.state.endSignal, 'hold valid evidence across a drop in readiness');
    h.video.readyState = 4;
    h.video.seekable = range(44);
    h.video.emit('canplay');
    assert.equal(h.queueMoves().length, 0, 'matching status alone does not establish native extent');
    h.video.seekable = range(45);
    h.video.emit('timeupdate');
    assert.deepEqual(h.reports().filter(r => r.ended).map(r => r.position_seconds), [65]);
    await flush();
    assert.equal(h.queueMoves().length, 1);
  });
}

for (const exact of [false, true]) {
  test(`Retry preserves ${exact ? 'a captured exact position' : 'the known-original clamp, not playable availability'}`, async () => {
    const h = await openGrowing({ status: { playback: { ...growing, duration_seconds: 45 } } });
    metadata(h.video, 30);
    if (exact) h.video.time = 49.125;
    else Object.assign(h.state, { resumeDone: false, resumeTarget: 49.125 });
    h.M.watch.retry();
    await flush();
    metadata(h.video, 60, 30);
    assert.deepEqual(h.video.assignments, []);
    h.video.seekable = range(60);
    h.video.emit('timeupdate');
    assert.deepEqual(h.video.assignments, [exact ? 49.125 : 45]);
    seeked(h.video);
    assert.equal(h.state.resumeDone, true);
  });
}

test('seeked at the exact rollback clock cannot promote provisional EOF', async () => {
  const h = await openFinal();
  h.video.time = 24.375;
  h.key('End');
  reachEOF(h.video);
  h.elapse(12_000);
  metadata(h.video, 24.375);
  assert.deepEqual(h.video.assignments, [24.375]);
  reachEOF(h.video);
  seeked(h.video);
  assert.equal(h.state.resumeDone, false);
  assert.ok(h.state.exactResume);
  assert.deepEqual(h.reports().filter(r => r.ended), []);
  assert.equal(h.queueMoves().length, 0);
});
