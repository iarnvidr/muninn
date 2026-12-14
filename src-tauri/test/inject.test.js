'use strict';
const test = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const SOURCE = fs.readFileSync(path.join(__dirname, '..', 'inject.js'), 'utf8');
const lib = require('../inject.js');

test('channel discovery reads both legacy and current channel renderers without credentials',()=>{
  const data={contents:[{channelRenderer:{channelId:'UCabcdefghijklmnopqrstuv',title:{simpleText:'First'}}},{lockupViewModel:{contentId:'UCzyxwvutsrqponmlkjihgfe',metadata:{lockupMetadataViewModel:{title:{content:'Second'}}}}}]};
  const channels=lib.channelCandidates(data);
  assert.deepEqual(channels.map(c=>c.name),['First','Second']);
  data.self=data;
  assert.equal(lib.channelCandidates(data).length,2,'cyclic page data is bounded');
});

test('video links are recognised in every shape YouTube uses', () => {
  const id = 'dQw4w9WgXcQ';
  assert.strictEqual(lib.videoIdFromHref('/watch?v=' + id + '&pp=abc', 'https://www.youtube.com/'), id);
  assert.strictEqual(lib.videoIdFromHref('https://www.youtube.com/watch?v=' + id + '&t=30s'), id);
  assert.strictEqual(lib.videoIdFromHref('https://m.youtube.com/watch?v=' + id), id);
  assert.strictEqual(lib.videoIdFromHref('/shorts/' + id), id);
  assert.strictEqual(lib.videoIdFromHref('/live/' + id + '?feature=share'), id);
  assert.strictEqual(lib.videoIdFromHref('https://youtu.be/' + id + '?si=x'), id);
  assert.strictEqual(lib.videoIdFromHref('https://www.youtube.com/embed/' + id), id);
});

test('everything else is left alone', () => {
  assert.strictEqual(lib.videoIdFromHref('/results?search_query=x'), null);
  assert.strictEqual(lib.videoIdFromHref('/@somechannel'), null);
  assert.strictEqual(lib.videoIdFromHref('/watch?v=short'), null, 'not an 11 character id');
  assert.strictEqual(lib.videoIdFromHref('/watch'), null);
  assert.strictEqual(lib.videoIdFromHref('https://example.org/watch?v=dQw4w9WgXcQ'), null, 'only YouTube hosts');
  assert.strictEqual(lib.videoIdFromHref('https://evilyoutube.com/watch?v=dQw4w9WgXcQ'), null);
  assert.strictEqual(lib.videoIdFromHref('not a url at all', 'not a base'), null);
  assert.strictEqual(lib.videoIdFromHref(undefined), null);
});

// A page just detailed enough for install(): records listeners and IPC calls.
function fakePage(config, url = 'https://www.youtube.com/', title = 'YouTube') {
  const calls = [];
  const timers = [];
  const docListeners = {};
  const winListeners = {};
  const sandbox = {
    __TAURI_INTERNALS__: { invoke: (cmd, args) => { calls.push([cmd, args]); return Promise.resolve(); } },
    location: { href: url },
    scrollY: 0,
    setInterval: () => 0,
    setTimeout: (callback, delay) => { timers.push({ callback, delay }); return timers.length; },
    MutationObserver: class { observe() {} },
    URL,
    Date,
    Math,
  };
  sandbox.History = class {
    pushState(_state, _unused, href) { sandbox.location.href = new URL(href, sandbox.location.href).href; }
    replaceState(_state, _unused, href) { sandbox.location.href = new URL(href, sandbox.location.href).href; }
  };
  sandbox.history = new sandbox.History();
  sandbox.document = {
    title,
    documentElement: {},
    getElementsByTagName: () => [],
    addEventListener: (n, f) => { (docListeners[n] = docListeners[n] || []).push(f); },
  };
  sandbox.addEventListener = (n, f) => { (winListeners[n] = winListeners[n] || []).push(f); };
  sandbox.globalThis = sandbox;
  if(config){sandbox.ytcfg={get:key=>config[key]};sandbox.crypto=require('node:crypto').webcrypto;sandbox.TextEncoder=TextEncoder;}
  vm.runInNewContext(SOURCE, sandbox);
  return { calls, docListeners, winListeners, sandbox, timers };
}

function clickOn(page, href, extra = {}) {
  const a = { tagName: 'A', href, parentNode: null };
  const ev = { type: 'click', target: a, defaultPrevented: false, prevented: false, stopped: false, metaKey: false, ctrlKey: false, button: 0, ...extra };
  ev.preventDefault = () => { ev.prevented = true; };
  ev.stopImmediatePropagation = () => { ev.stopped = true; };
  page.docListeners.click.forEach((f) => f(ev));
  return ev;
}

test('a click on a video link goes to Muninn and never reaches YouTube', () => {
  const page = fakePage();
  const ev = clickOn(page, 'https://www.youtube.com/watch?v=dQw4w9WgXcQ&pp=x');
  assert.ok(ev.prevented && ev.stopped);
  assert.strictEqual(JSON.stringify(page.calls.filter((c) => c[0] === 'page_open_video')), JSON.stringify([['page_open_video', { video_id: 'dQw4w9WgXcQ', background: false }]]));
});

test('ctrl/cmd/middle click opens the video in a background tab', () => {
  const page = fakePage();
  clickOn(page, 'https://www.youtube.com/watch?v=dQw4w9WgXcQ', { metaKey: true });
  clickOn(page, 'https://www.youtube.com/shorts/aaaaaaaaaaa', { button: 1 });
  const opens = page.calls.filter((c) => c[0] === 'page_open_video').map((c) => c[1].background);
  assert.strictEqual(JSON.stringify(opens), JSON.stringify([true, true]));
});

test('other links and clicks on non-links are untouched', () => {
  const page = fakePage();
  const ev = clickOn(page, 'https://www.youtube.com/@chan');
  assert.ok(!ev.prevented);
  const plain = { type: 'click', target: { tagName: 'DIV', parentNode: null }, preventDefault() { throw new Error('no'); } };
  page.docListeners.click.forEach((f) => f(plain));
  assert.strictEqual(page.calls.filter((c) => c[0] === 'page_open_video').length, 0);
});

test("YouTube's own navigation to a video is handed over too", () => {
  const page = fakePage();
  page.winListeners['yt-navigate-start'].forEach((f) => f({ detail: { url: '/watch?v=dQw4w9WgXcQ' }, stopImmediatePropagation() {} }));
  assert.strictEqual(page.calls.filter((c) => c[0] === 'page_open_video').length, 1);
  page.calls.length = 0;
  page.winListeners['yt-navigate-start'].forEach((f) => f({ detail: { url: '/feed/subscriptions' } }));
  assert.strictEqual(page.calls.length, 0);
});

test('page state reports the url, title and scroll position; bursts are throttled', () => {
  const page = fakePage();
  page.winListeners.load.forEach((f) => f());
  page.sandbox.scrollY = 1234.4;
  page.winListeners['yt-navigate-finish'].forEach((f) => f());
  const states = () => page.calls.filter((c) => c[0] === 'page_state');
  assert.strictEqual(states().length, 2);
  assert.equal(states()[0][1].title, 'YouTube');
  assert.strictEqual(JSON.stringify(states()[1][1]), JSON.stringify({ url: 'https://www.youtube.com/', title: '', scroll_y: 1234, generation: null, scroll_restore_pending: false, sequence: 2 }));
  // Scrolling fires constantly: only the first event in a window reports.
  page.sandbox.scrollY = 5000;
  for (let i = 0; i < 20; i++) page.winListeners.scroll.forEach((f) => f());
  assert.strictEqual(states().length, 3);
});

test('SPA reports URL and scroll without adopting a late DOM title', () => {
  const page = fakePage();
  const emit = (event, detail) => page.winListeners[event].forEach(f => f({ detail }));
  const state = () => page.calls.filter(c => c[0] === 'page_state').at(-1)[1];
  emit('load');
  assert.equal(state().title, 'YouTube');
  for (const url of ['/feed/history', '/feed/subscriptions']) {
    const detail = { url, endpoint: {} };
    emit('yt-navigate-start', detail);
    page.sandbox.location.href = 'https://www.youtube.com' + url;
    emit('yt-navigate-finish', detail);
  }
  page.sandbox.document.title = 'Late History title';
  page.sandbox.scrollY = 87;
  emit('yt-navigate-finish', { url: '/feed/subscriptions' });
  assert.equal(state().title, '');
  assert.equal(state().url, 'https://www.youtube.com/feed/subscriptions');
  assert.equal(state().scroll_y, 87);
});

test('returning to the initial URL in the SPA cannot restore DOM title trust', () => {
  const page = fakePage();
  const emit = (event, detail) => page.winListeners[event].forEach(f => f({ detail }));
  emit('load');
  emit('yt-navigate-start', {});
  emit('yt-navigate-finish', { url: '/' });
  page.sandbox.document.title = 'Unrelated title';
  emit('load');
  assert.equal(page.calls.filter(c => c[0] === 'page_state').at(-1)[1].title, '');
});

test('a same-URL finish before load disarms title sampling without a visible start', () => {
  const page = fakePage();
  page.winListeners['yt-navigate-finish'].forEach(f => f({ detail: { url: '/' } }));
  page.sandbox.document.title = 'Late SPA title';
  page.winListeners.load.forEach(f => f());
  assert.equal(page.calls.filter(c => c[0] === 'page_state').at(-1)[1].title, '');
});

test('a fresh document resynchronizes its title after uncorrelated SPA events', () => {
  const page = fakePage();
  const url = 'https://www.youtube.com/feed/subscriptions';
  page.winListeners['yt-navigate-start'].forEach(f => f({ detail: { endpoint: {} } }));
  page.sandbox.location.href = url;
  page.winListeners['yt-navigate-finish'].forEach(f => f({ detail: { url } }));
  assert.equal(page.calls.filter(c => c[0] === 'page_state').at(-1)[1].title, '');
  const reloaded = fakePage(undefined, url, 'Subscriptions - YouTube');
  reloaded.winListeners.load.forEach(f => f());
  const state = reloaded.calls.filter(c => c[0] === 'page_state').at(-1)[1];
  assert.equal(state.url, url);
  assert.equal(state.title, 'Subscriptions - YouTube');
});

test('a document report carries the native generation after assignment', () => {
  const page = fakePage();
  page.winListeners.load.forEach(f => f());
  const state = () => page.calls.filter(c => c[0] === 'page_state').at(-1)[1];
  assert.equal(state().generation, null);
  page.sandbox.__muninnReportDocument(42, undefined, undefined, page.sandbox.__muninnDocumentNonce());
  assert.equal(state().generation, 42);
  assert.equal(state().sequence, 2);
  assert.equal(state().title, page.sandbox.document.title);
});

test('a new document protects saved scroll until the matching restore succeeds', () => {
  const page = fakePage();
  const { sandbox, timers } = page;
  const url = sandbox.location.href;
  const state = () => page.calls.filter(c => c[0] === 'page_state').at(-1)?.[1];
  sandbox.scrollTo = (_x, y) => { sandbox.scrollY = y; };
  sandbox.__muninnReportDocument(41, url, 100, 'different-document');
  assert.equal(state(), undefined);
  sandbox.__muninnReportDocument(42, url, 300, sandbox.__muninnDocumentNonce());
  assert.equal(state().scroll_y, 0);
  assert.equal(state().scroll_restore_pending, true);
  timers.find(t => t.delay === 0).callback();
  assert.equal(state().generation, 42);
  assert.equal(state().scroll_y, 300);
  assert.equal(state().scroll_restore_pending, false);
});

test('a same-document URL change still accepts report generation but not scroll', () => {
  const page = fakePage();
  const { sandbox, timers } = page;
  const oldUrl = sandbox.location.href;
  const scrolls = [];
  sandbox.scrollTo = (...args) => scrolls.push(args);
  sandbox.History.prototype.pushState.call(sandbox.history, {}, '', '/feed/subscriptions');
  sandbox.__muninnReportDocument(42, oldUrl, 300, sandbox.__muninnDocumentNonce());
  const state = page.calls.filter(c => c[0] === 'page_state').at(-1)?.[1];
  assert.equal(state.generation, 42);
  assert.equal(state.url, sandbox.location.href);
  assert.equal(state.scroll_restore_pending, false);
  timers.forEach(t => t.callback());
  assert.deepEqual(scrolls, []);
});

test('a history round trip cancels pending scroll even at the same final URL', () => {
  const { sandbox, timers } = fakePage();
  const { history, location } = sandbox;
  const url = location.href;
  const scrolls = [];
  sandbox.scrollTo = (x, y) => { scrolls.push([x, y]); sandbox.scrollY = y; };
  sandbox.__muninnReportDocument(42, url, 100, sandbox.__muninnDocumentNonce());
  history.replaceState({}, '', url);
  timers.find(t => t.delay === 0).callback();
  sandbox.__muninnReportDocument(43, url, 200, sandbox.__muninnDocumentNonce());
  sandbox.History.prototype.pushState.call(history, {}, '', '/feed/subscriptions');
  sandbox.History.prototype.replaceState.call(history, {}, '', url);
  timers.forEach(t => t.callback());
  assert.deepEqual(scrolls, [[0, 100]]);
});

test('the script never throws into the page when IPC is missing', () => {
  const page = fakePage();
  delete page.sandbox.__TAURI_INTERNALS__;
  assert.doesNotThrow(() => clickOn(page, 'https://www.youtube.com/watch?v=dQw4w9WgXcQ'));
});

test('account identity is opaque, changes with the selected account and is not guessed when unavailable',async()=>{
  const config={LOGGED_IN:true,DATASYNC_ID:'fixture-account-identity',SESSION_INDEX:0};const p=fakePage(config);
  const first=await lib.accountKey(p.sandbox);assert.match(first,/^[a-f0-9]{64}$/);assert.ok(!first.includes(config.DATASYNC_ID));
  config.SESSION_INDEX=1;assert.notEqual(await lib.accountKey(p.sandbox),first);
  config.LOGGED_IN=false;assert.equal(await lib.accountKey(p.sandbox),null);
  config.LOGGED_IN=true;delete config.DATASYNC_ID;assert.equal(await lib.accountKey(p.sandbox),null);
});
test('page observations distinguish unknown, signed in and signed out without sending raw identity',async()=>{
  const config={LOGGED_IN:true,DATASYNC_ID:'fixture-private-identity',SESSION_INDEX:0};const p=fakePage(config);
  p.winListeners.load.forEach(f=>f());
  for(let i=0;i<200&&!p.calls.some(c=>c[1].account_key);i++)await new Promise(resolve=>setTimeout(resolve,10));
  const states=()=>p.calls.filter(c=>c[0]==='page_state').map(c=>c[1]);
  assert.equal(states().at(-1).signed_in,true);assert.match(states().at(-1).account_key,/^[a-f0-9]{64}$/);assert.ok(!JSON.stringify(p.calls).includes(config.DATASYNC_ID));
  config.LOGGED_IN=false;p.winListeners['yt-navigate-finish'].forEach(f=>f());
  assert.equal(states().at(-1).signed_in,false);assert.equal(states().at(-1).account_key,null);
  const unknown=fakePage();unknown.winListeners.load.forEach(f=>f());assert.equal(unknown.calls[0][1].signed_in,undefined);
});
test('account switch in the same document cannot relabel the previous account DOM as new subscriptions',async()=>{
  const config={LOGGED_IN:true,DATASYNC_ID:'account-a',SESSION_INDEX:0},p=fakePage(config);
  p.sandbox.location.pathname='/feed/channels';p.sandbox.ytInitialData={channelRenderer:{channelId:'UCabcdefghijklmnopqrstuv',title:{simpleText:'Old account channel'}}};
  p.winListeners.load.forEach(f=>f());
  for(let i=0;i<200&&!p.calls.some(c=>c[1].account_key);i++)await new Promise(resolve=>setTimeout(resolve,10));
  assert.equal(p.calls.at(-1)[1].channels.length,1);
  config.DATASYNC_ID='account-b';p.winListeners['yt-navigate-finish'].forEach(f=>f());
  const latest=p.calls.at(-1)[1];assert.equal(latest.channel_status,'error');assert.equal(latest.channels.length,0,'fresh document required before binding old DOM to a changed account');
});

test('install is idempotent', () => {
  const page = fakePage();
  vm.runInNewContext(SOURCE, page.sandbox);
  assert.strictEqual(page.docListeners.click.length, 1);
});

test('throttle runs at most once per window and keeps the last call', () => {
  let n = 0;
  const f = lib.throttle(() => { n++; }, 50);
  f(); f(); f();
  assert.strictEqual(n, 1);
});
