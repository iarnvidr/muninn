'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const L = require('../lib.js');
test('upload age handles Danish and English cards without interpreting a view count as a date', () => {
  for (const [raw,seconds] of [
    ['3 uger siden',1814400],['for 2 timer siden',7200],['1 md. siden',2592000],
    ['1 år siden',31536000],['4 dage siden',345600],['5 min. siden',300],
    ['Streamed 4 hours ago',14400],['an hour ago',3600],['2 weeks ago',1209600],
    ['2026-12-27',86400]
  ]) assert.equal(L.uploadAge(raw,Date.parse('2026-12-28')).seconds,seconds,raw);
  for(const raw of [null,'','1.047','3,8 mio.','LIVE','272','1K views'])
    assert.equal(L.uploadAge(raw),null);
});
test('age filters keep the original order available and unknown dates last in both sorts',()=>{
  const rows=['3 days ago','2 years ago',null,'1 hour ago','3 days ago'].map((value,id)=>({id,age:L.uploadAge(value)}));
  const ids=(range,sort)=>L.ageSelection(rows,range,sort).map(x=>x.id);
  assert.deepEqual(ids('','new'),[3,0,4,1,2]);
  assert.deepEqual(ids('','old'),[1,0,4,3,2]);
  assert.deepEqual(ids('7','new'),[3,0,4]);
  assert.deepEqual(ids('1','default'),[3]);
  assert.deepEqual(ids('older','default'),[1]);
  assert.deepEqual(ids('','default'),[0,1,2,3,4]);
});
test('playlist-only watch tab enters player view without a video id', () => {
  assert.equal(L.chooseView(null, { face: 'watch', video_id: null, playlist: { list_id: 'PLtest' }, live: false }), 'watch');
  assert.equal(L.chooseView(null, { face: 'watch', video_id: null, playlist: null, live: true }), 'native');
});

test('Settings account state follows only observed live account state and stays privacy-safe', () => {
  assert.deepEqual(L.observedAccountState(null), { state: 'not_observed', label: 'YouTube sign-in has not been observed yet', canSignIn: true });
  assert.equal(L.observedAccountState({state:'signed_in',verified:false}).label, 'Signed in to YouTube');
  assert.equal(L.observedAccountState({state:'signed_out'}).state, 'signed_out');
  assert.equal(JSON.stringify(L.observedAccountState({state:'signed_in', account_key:'secret'})).includes('secret'), false);
  assert.equal(L.observedAccountState({state:'logged_in'}).state, 'not_observed');
});

test('Settings readiness separates tools, trust, and observed playback health', () => {
  assert.deepEqual(L.settingsReadiness({ytdlp:{installed:true},ffmpeg:{found:false}}, null, null), {
    downloader:'available', ffmpeg:'unavailable', trust:'unavailable', playback:'not_observed'
  });
  assert.deepEqual(L.settingsReadiness({ytdlp:{installed:true},ffmpeg:{found:true}}, {state:'needed'}, {state:'error'}), {
    downloader:'available', ffmpeg:'available', trust:'needed', playback:'error'
  });
});

test('playback stall sample safely evaluates lazy diagnostic fields', () => {
  const video = { readyState: 0 };
  const sample = L.playbackStallSample(video, { original_time: () => { throw Error('hostile currentTime getter'); } });
  assert.equal(sample.original_time, null);
  assert.equal(sample.time, null);
});

test('playback stall sample falls back when fields accessors and clock throw', () => {
  const fields = { reason: 'waiting', source_instance: 'source' };
  Object.defineProperty(fields, 'video_id', { enumerable: true, get() { throw Error('hostile field'); } });
  const now = Date.now;
  Date.now = () => { throw Error('clock'); };
  try {
    assert.deepEqual(L.playbackStallSample({ readyState: 0 }, fields), {
      reason: 'waiting', source_instance: 'source', sampled_at: null,
    });
  } finally { Date.now = now; }
});

test('playback stall samples are bounded and source scoped', () => {
  const video = { readyState: 0 };
  for (const name of ['currentTime', 'duration', 'buffered', 'seekable', 'getVideoPlaybackQuality']) Object.defineProperty(video, name, { configurable: true, get() { throw Error('early getter'); } });
  const before = L.playbackStallSample(video, { source_instance: 'one', reason: 'waiting' });
  assert.equal(before.time, null);
  video.readyState = 2;
  for (const name of ['currentTime', 'duration', 'getVideoPlaybackQuality']) Object.defineProperty(video, name, { configurable: true, value: name === 'currentTime' ? 42 : name === 'duration' ? 90 : () => ({ totalVideoFrames: 7 }) });
  for (const name of ['buffered', 'seekable']) Object.defineProperty(video, name, { configurable: true, value: { length: 12, start: i => i, end: i => i + 1 } });
  Object.assign(video, { networkState: 2, paused: false, seeking: false, webkitDecodedFrameCount: 7 });
  const one = L.playbackStallSample(video, { source_instance: 'one', reason: 'stalled', url: 'https://fixture/path?credential=marker' });
  const two = L.playbackStallSample(video, { source_instance: 'two', reason: 'waiting' });
  assert.equal(one.time, 42);
  assert.equal(one.buffered.length, 8);
  assert.notEqual(one.source_instance, two.source_instance);
  assert.ok(JSON.stringify(one).length < 4000);
  assert.doesNotMatch(JSON.stringify(one), /fixture|credential|marker/);
  const unsafe = L.playbackStallSample(video, { reason: 'waiting', path: '/private/movie', credential: 'secret', url_path: '/media/token' });
  assert.equal('path' in unsafe, false);
  assert.equal('credential' in unsafe, false);
  assert.equal('url_path' in unsafe, false);
});

test('playback stall samples coerce hostile paused and seeking getters to primitive booleans or null', () => {
  const video = { readyState: 2, currentTime: 1, duration: 2 };
  Object.defineProperty(video, 'paused', { get() { return { unsafe: true }; } });
  Object.defineProperty(video, 'seeking', { get() { throw Error('hostile getter'); } });
  const sample = L.playbackStallSample(video, {});
  assert.equal(sample.paused, null);
  assert.equal(sample.seeking, null);
  assert.equal(JSON.stringify(sample).includes('unsafe'), false);
});

test('playback stall samples safely reject hostile native values in every sampled field', () => {
  const throwing = { valueOf() { throw Error('valueOf'); }, toString() { throw Error('toString'); } };
  const hostile = [Symbol('hostile'), throwing, 1n, function hostile() {}];
  for (const value of hostile) {
    const video = { readyState: 2, currentTime: 1, duration: 2, networkState: 2, paused: false, seeking: false,
      webkitDecodedFrameCount: 3, getVideoPlaybackQuality() { return { totalVideoFrames: value }; },
      buffered: { length: 1, start: () => value, end: () => 1 }, seekable: { length: 1, start: () => 0, end: () => value } };
    for (const name of ['readyState', 'currentTime', 'duration', 'networkState', 'paused', 'seeking', 'webkitDecodedFrameCount']) {
      Object.defineProperty(video, name, { configurable: true, get: () => value });
    }
    let sample;
    assert.doesNotThrow(() => { sample = L.playbackStallSample(video, {}); });
    assert.ok(JSON.stringify(sample).length < 4000);
    assert.equal(sample.ready_state, null);
    assert.equal(sample.time, null);
    assert.equal(sample.duration, null);
    assert.equal(sample.network_state, null);
    assert.equal(sample.paused, null);
    assert.equal(sample.seeking, null);
  }
  const video = { readyState: 2, currentTime: 1, duration: 2,
    buffered: { get length() { return Symbol('length'); } }, seekable: { length: 1, start: () => 0, end: () => 1 } };
  assert.doesNotThrow(() => L.playbackStallSample(video, {}));
});

test('playback stall samples survive throwing native media getters and range methods', () => {
  const makeVideo = () => ({ readyState: 2, currentTime: 42, duration: 90, networkState: 2, paused: false, seeking: false,
    buffered: { length: 1, start: () => 0, end: () => 5 }, seekable: { length: 1, start: () => 0, end: () => 90 } });
  for (const [name, value] of [
    ['readyState', undefined], ['buffered', undefined], ['seekable', undefined],
    ['buffered', { get length() { return 1; }, start() { throw Error('range start'); }, end: () => 5 }],
    ['seekable', { get length() { return 1; }, start: () => 0, end() { throw Error('range end'); } }],
  ]) {
    const video = makeVideo();
    Object.defineProperty(video, name, { configurable: true, get() { if (value !== undefined) return value; throw Error(name); } });
    const sample = L.playbackStallSample(video, {});
    assert.equal(sample.time, name === 'readyState' ? null : 42);
    assert.equal(sample.duration, name === 'readyState' ? null : 90);
    assert.equal(sample.network_state, 2);
    assert.ok(JSON.stringify(sample).length < 4000);
  }
});

test('playback stall samples cap hostile values and recover from a throwing quality getter', () => {
  const video = { readyState: 1, currentTime: 42, duration: 90, networkState: 2, paused: false, seeking: false,
    buffered: { length: 10000, start: i => i, end: i => i + 1 }, seekable: { length: 10000, start: i => i, end: i => i + 1 },
    webkitDecodedFrameCount: 17, getVideoPlaybackQuality() { throw Error('unsupported'); } };
  const sample = L.playbackStallSample(video, {
    video_id: 'v'.repeat(10000), source_instance: { nested: 'private' }, reason: 'r'.repeat(10000),
    version: NaN, window_offset: Infinity, resume_target: 7, resume_pending: 'yes', resume_done: true,
  });
  assert.ok(JSON.stringify(sample).length <= 3900);
  assert.equal(sample.time, 42);
  assert.equal(sample.duration, 90);
  assert.equal(sample.ready_state, 1);
  assert.equal(sample.decoded_frames, 17);
  for (const value of Object.values(sample)) {
    if (Array.isArray(value)) for (const pair of value) assert.ok(pair.every(item => item === null || typeof item === 'number'));
    else assert.ok(value === null || ['string', 'number', 'boolean'].includes(typeof value));
  }
  assert.ok(sample.video_id.length <= 64);
  assert.equal(sample.source_instance, null);
  assert.equal(sample.version, null);
  assert.equal(sample.resume_pending, null);
});

test('playback diagnostics do not query native ranges before metadata', () => {
  const video = { readyState: 0 };
  for (const name of ['buffered', 'seekable']) {
    Object.defineProperty(video, name, { configurable: true, get() { throw Error('native range queried too early'); } });
    assert.deepEqual(L.mediaRanges(video, name), []);
    Object.defineProperty(video, name, { value: { length: 1, start: () => 0, end: () => 90 } });
  }
  video.readyState = 1;
  assert.deepEqual(L.mediaRanges(video, 'seekable'), [[0, 90]]);
});

test('a stop waiter drains later stops before permitting the same entry to reopen', async () => {
  const resolvers = [];
  const stops = L.stopBarrier(() => new Promise(resolve => resolvers.push(resolve)));
  const tick = () => new Promise(resolve => setImmediate(resolve));
  stops.queue('video.720');
  await tick();
  let finished = false;
  const waiter = stops.wait('video.720').then(() => { finished = true; });
  stops.queue('video.720');
  resolvers[0]();
  await tick();
  assert.equal(resolvers.length, 2);
  assert.equal(finished, false);
  const secondWaiter = stops.waitVideo('video');
  await tick();
  assert.equal(finished, false);
  resolvers[1]();
  await Promise.all([waiter, secondWaiter]);
  assert.equal(finished, true);
});

test('a failed stop is retried, and a second failure blocks reopening', async () => {
  let calls = 0;
  const stops = L.stopBarrier(() => { if (++calls === 1) return Promise.reject(new Error('temporary')); return Promise.resolve(); });
  stops.queue('video.720').catch(() => {});
  await stops.waitVideo('video');
  assert.equal(calls, 2);
  const broken = L.stopBarrier(() => Promise.reject(new Error('still stopping')));
  broken.queue('video.720').catch(() => {});
  await assert.rejects(broken.waitVideo('video'), /still stopping/);
});

test('library search matches words across title/channel and ranks title relevance', () => {
  const e = { id: 'copy', video_id: 'abcdefghijk', title: 'Rust async explained', channel: 'Code Studio' };
  assert.equal(L.entryMatches(e, 'all', 'STUDIO rust'), true);
  assert.equal(L.entryMatches(e, 'all', 'rust piano'), false);
  assert.equal(L.entryMatches(e, 'all', 'abcdefghijk'), true);
  assert.ok(L.librarySearchScore(e, 'rust') > L.librarySearchScore({ title: 'Other', channel: 'Rust' }, 'rust'));
  assert.equal(L.librarySearchScore(e, '   '), 0);
});

test('library browsing groups copies without losing the management entries', () => {
  const entries = [
    { id: 'link:v', video_id: 'v', state: 'link' },
    { id: 'v.720', video_id: 'v', status: 'complete', actual_height: 720 },
    { id: 'v.audio', video_id: 'v', status: 'complete', protected: true },
    { id: 'w.360', video_id: 'w', status: 'complete', actual_height: 360 },
    { id: 'w.720', video_id: 'w', status: 'complete', actual_height: 720 },
  ];
  const videos = L.libraryVideos(entries);
  assert.equal(videos.length, 2);
  assert.equal(videos[0].id, 'v.audio');
  assert.equal(videos[0].copy_count, 3);
  assert.equal(videos[1].id, 'w.720');
  assert.equal(videos[1].copy_count, 2);
  assert.equal(entries.length, 5);
  assert.equal(entries[0].copy_count, undefined);
});

test('fmtClock formats m:ss and h:mm:ss and survives garbage', () => {
  assert.equal(L.fmtClock(0), '0:00');
  assert.equal(L.fmtClock(65.9), '1:05');
  assert.equal(L.fmtClock(3600), '1:00:00');
  assert.equal(L.fmtClock(3725), '1:02:05');
  for (const bad of [NaN, null, undefined, -5, Infinity]) assert.equal(L.fmtClock(bad), '0:00');
  assert.equal(L.fmtDuration(null), '');
  assert.equal(L.fmtDuration(0), '');
  assert.equal(L.fmtDuration(754), '12:34');
});

test('cleanup point follows the configured percentage and playback-report rounding', () => {
  const policy = { action: 'delete', completion_percent: 95 };
  assert.deepEqual(L.cleanupPoint(policy, 600, 569.9), { seconds: 570, fraction: .95, reached: false });
  assert.equal(L.cleanupPoint(policy, 600, 570).reached, true);
  assert.equal(L.cleanupPoint({ ...policy, completion_percent: 80 }, 600, 480).seconds, 480);
  // Backend receives floor(position) / round(duration), not the displayed fraction.
  assert.equal(L.cleanupPoint(policy, 359.46, 341.9).reached, false);
  assert.equal(L.cleanupPoint(policy, 359.46, 342).reached, true);
  assert.equal(L.cleanupPoint({ ...policy, completion_percent: 100 }, 600, 600).reached, true);
});

test('no cleanup marker for disabled/keep policies or an unknown timeline', () => {
  for (const action of [null, 'keep']) assert.equal(L.cleanupPoint({ action, completion_percent: 95 }, 600, 580), null);
  for (const duration of [0, .1, NaN, Infinity, null]) assert.equal(L.cleanupPoint({ action: 'delete', completion_percent: 95 }, duration, 580), null);
  assert.equal(L.cleanupPoint(null, 600, 580), null);
  assert.equal(L.cleanupPoint({ action: 'delete', completion_percent: 101 }, 600, 580), null);
});

test('byte, count and relative time formatting', () => {
  assert.equal(L.fmtBytes(0), '0 B');
  assert.equal(L.fmtBytes(1500), '1.50 KB');
  assert.equal(L.fmtBytes(20e9), '20.0 GB');
  assert.equal(L.fmtBytes(null), '-');
  assert.equal(L.fmtBytesBin(1073741824 * 20), '20.0 GiB');
  assert.equal(L.fmtCount(999), '999');
  assert.equal(L.fmtCount(1204), '1.2K');
  assert.equal(L.fmtCount(15300), '15K');
  assert.equal(L.fmtCount(2500000), '2.5M');
  assert.equal(L.relTime(1000, 1000 + 10e3), 'just now');
  assert.equal(L.relTime(0, 3 * 3600e3), '3 h ago');
  assert.equal(L.relTime(3 * 3600e3, 0), 'in 3 h');
  assert.equal(L.pct(0.426), 43);
  assert.equal(L.pct(7), 100);
  assert.equal(L.qLabel('audio'), 'audio');
  assert.equal(L.qLabel('480'), '480p');
});

test('chooseView implements the content area rule', () => {
  const yt = { face: 'yt', live: true };
  assert.equal(L.chooseView(null, null), 'empty');
  assert.equal(L.chooseView(null, yt), 'native');
  assert.equal(L.chooseView(null, { face: 'yt', live: false }), 'restore');
  assert.equal(L.chooseView(null, { face: 'watch', video_id: 'aaaaaaaaaaa', live: false }), 'watch');
  assert.equal(L.chooseView(null, { face: 'watch', video_id: 'aaaaaaaaaaa', live: true }), 'watch');
  assert.equal(L.chooseView('library', yt), 'internal');
  assert.equal(L.chooseView('settings', null), 'internal');
  // A watch tab without a video id is not a watch view.
  assert.equal(L.chooseView(null, { face: 'watch', video_id: null, live: false }), 'restore');
});

test('address text and tab titles', () => {
  assert.equal(L.addressText(null), '');
  assert.equal(L.addressText({ face: 'watch', video_id: 'abcdefghijk', url: 'x' }), 'https://www.youtube.com/watch?v=abcdefghijk');
  assert.equal(L.addressText({ face: 'yt', url: 'https://www.youtube.com/' }), 'https://www.youtube.com/');
  assert.equal(L.tabTitle({ title: '  Home  ' }), 'Home');
  assert.equal(L.tabTitle({ face: 'yt', url: 'https://www.youtube.com/feed' }), 'youtube.com');
  assert.equal(L.tabTitle({ face: 'watch' }), 'Title not loaded yet');
  assert.equal(L.tabTitle({}), 'New tab');
  const id='UCabcdefghijklmnopqrstuv';
  assert.equal(L.channelUrl(id), 'https://www.youtube.com/channel/'+id+'/videos');
  assert.equal(L.channelUrl('@Øster'), 'https://www.youtube.com/@%C3%98ster/videos');
  for (const invalid of ['UC123', '@bad/other', '@bad?x', 'https://example.com', null])
    assert.equal(L.channelUrl(invalid), null);
});

test('extractVideoId', () => {
  assert.equal(L.extractVideoId('https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=3'), 'dQw4w9WgXcQ');
  assert.equal(L.extractVideoId('https://youtu.be/dQw4w9WgXcQ'), 'dQw4w9WgXcQ');
  assert.equal(L.extractVideoId('https://www.youtube.com/shorts/dQw4w9WgXcQ'), 'dQw4w9WgXcQ');
  assert.equal(L.extractVideoId('lofi hip hop'), '');
});

test('canHibernate only for live YouTube pages', () => {
  assert.equal(L.canHibernate({ face: 'yt', state: 'live', live: true }), true);
  assert.equal(L.canHibernate({ face: 'yt', state: 'sleeping', live: false }), false);
  assert.equal(L.canHibernate({ face: 'yt', state: 'restoring', live: false }), false);
  assert.equal(L.canHibernate({ face: 'watch', state: 'live', live: true }), false);
  assert.equal(L.canHibernate(null), false);
});

test('window shortcuts', () => {
  const k = (key, o) => L.shortcutAction(Object.assign({ key }, o));
  assert.equal(k('t', { metaKey: true }), 'new-tab');
  assert.equal(k('T', { ctrlKey: true }), null);
  assert.equal(k('w', { metaKey: true }), 'close-tab');
  assert.equal(k('w', { ctrlKey: true }), null);
  assert.equal(k('l', { ctrlKey: true }), 'focus-address');
  assert.equal(k('r', { metaKey: true }), 'reload');
  assert.equal(k(',', { metaKey: true }), 'settings');
  assert.equal(k(',', { ctrlKey: true }), 'settings');
  assert.equal(k(',', {}), null);
  assert.equal(k(',', { metaKey: true, shiftKey: true }), null);
  assert.equal(k('[', { metaKey: true }), 'back');
  assert.equal(k(']', { metaKey: true }), 'forward');
  assert.equal(k('[', { ctrlKey: true }), null);
  assert.equal(k('t', {}), null);
  assert.equal(k('t', { metaKey: true, altKey: true }), null);
  assert.equal(k('t', { metaKey: true, shiftKey: true }), null);
});

test('saved login is separate from the live subscription account observation', () => {
  assert.match(L.youtubeSessionLabel({state:'present',value:'secret'}), /Saved YouTube login detected/);
  assert.equal(L.observedAccountState(null).state,'not_observed');
  assert.match(L.youtubeSessionLabel({state:'absent'}), /No saved YouTube login/);
  assert.match(L.youtubeSessionLabel(null), /does not mean you are signed out/);
  assert.doesNotMatch(L.youtubeSessionLabel({state:'present',value:'secret'}), /secret/);
});

test('YouTube-style player keys and protected editing/native contexts', () => {
  const div = { tag: 'DIV' };
  assert.equal(L.playerKeyAction({ key: ' ' }, div), 'toggle');
  assert.deepEqual(L.playerKeyAction({ key: 'ArrowLeft' }, div), { seek: -5 });
  assert.deepEqual(L.playerKeyAction({ key: 'ArrowRight' }, div), { seek: 5 });
  assert.equal(L.playerKeyAction({ key: 'f' }, div), 'fullscreen');
  assert.equal(L.playerKeyAction({ key: 'M' }, div), 'mute');
  assert.equal(L.playerKeyAction({ key: 'x' }, div), null);
  assert.equal(L.playerKeyAction({ key: ' ' }, { tag: 'INPUT', type: 'text' }), null);
  assert.equal(L.playerKeyAction({ key: 'm' }, { tag: 'INPUT', type: 'search' }), null);
  assert.equal(L.playerKeyAction({ key: 'f' }, { tag: 'SELECT' }), null);
  assert.equal(L.playerKeyAction({ key: 'f' }, { tag: 'DIV', editable: true }), null);
  // Range sliders own their arrow navigation; player shortcuts must not intercept them.
  assert.equal(L.playerKeyAction({ key: 'ArrowRight' }, { tag: 'INPUT', type: 'range' }), null);
  // a focused button handles space itself
  assert.equal(L.playerKeyAction({ key: ' ' }, { tag: 'BUTTON' }), null);
  assert.equal(L.playerKeyAction({ key: 'f', metaKey: true }, div), null);
  assert.deepEqual(L.playerKeyAction({ key: 'J' }, div), { seek: -10 });
  assert.deepEqual(L.playerKeyAction({ key: 'l' }, div), { seek: 10 });
  assert.deepEqual(L.playerKeyAction({ key: 'ArrowUp' }, div), { volume: 5 });
  assert.deepEqual(L.playerKeyAction({ key: 'ArrowDown' }, div), { volume: -5 });
  assert.deepEqual(L.playerKeyAction({ key: '7' }, div), { percent: 70 });
  assert.equal(L.playerKeyAction({ key: 'Home' }, div), 'start');
  assert.equal(L.playerKeyAction({ key: 'End' }, div), 'end');
  assert.equal(L.playerKeyAction({ key: '.' }, div), 'frame-forward');
  assert.deepEqual(L.playerKeyAction({ key: '>' }, div), { speed: 1 });
  assert.equal(L.playerKeyAction({ key: 'i' }, div), 'pip');
  assert.equal(L.playerKeyAction({ key: 't' }, div), 'theatre');
  assert.equal(L.playerKeyAction({ key: 'T' }, div), 'theatre');
  for (const modifiers of [{ctrlKey:true},{metaKey:true},{altKey:true}]) assert.equal(L.playerKeyAction({key:'t',...modifiers},div),null);
  assert.equal(L.playerKeyAction({key:'t',isComposing:true},div),null);
  assert.equal(L.playerKeyAction({key:'t'}, {tag:'INPUT',type:'text'}),null);
  assert.equal(L.playerKeyAction({key:'t'}, {tag:'BUTTON'}),null);
  assert.equal(L.playerKeyAction({key:'t'}, {tag:'DIV',editable:true}),null);
  for (const [key,action] of [['N','queue-next'],['P','queue-previous']]) {
    assert.equal(L.playerKeyAction({key,shiftKey:true},div),action);
    assert.equal(L.playerKeyAction({key},div),null);
    for (const modifiers of [{ctrlKey:true},{metaKey:true},{altKey:true},{isComposing:true}])
      assert.equal(L.playerKeyAction({key,shiftKey:true,...modifiers},div),null);
    for (const target of [{tag:'INPUT',type:'text'},{tag:'BUTTON'},{tag:'DIV',editable:true}])
      assert.equal(L.playerKeyAction({key,shiftKey:true},target),null);
  }
  assert.equal(L.playerKeyAction({ key: 'k', isComposing: true }, div), null);
  assert.equal(L.playerKeyAction({ key: 'j', ctrlKey: true }, div), null);
  assert.equal(L.playerKeyAction({ key: 'j' }, { tag: 'BUTTON' }), null);
});

test('plain t on an ordinary button does not activate theatre; a tab button passes it through', () => {
  const keydown = { key: 't' };
  assert.equal(L.playerKeyAction(keydown, { tag: 'BUTTON' }), null);
  assert.equal(L.playerKeyAction(keydown, { tag: 'BUTTON', tabControl: true }), 'theatre');
});

test('mediaUrl: files carry the token, HLS already has it in the path', () => {
  const o = 'http://127.0.0.1:47871';
  assert.equal(L.mediaUrl({ ready: true, kind: 'file', url_path: '/media/abc.360' }, o, 'tok en'), o + '/media/abc.360?token=tok%20en');
  assert.equal(L.mediaUrl({ ready: true, kind: 'hls', url_path: '/h/TOK/abc.360/index.m3u8' }, o, 'TOK'), o + '/h/TOK/abc.360/index.m3u8');
  assert.equal(L.mediaUrl({ ready: false, kind: 'hls', url_path: '/h/x' }, o, 't'), null);
  assert.equal(L.mediaUrl(null, o, 't'), null);
  assert.equal(L.withToken('/thumb/a', 't'), '/thumb/a?token=t');
  assert.equal(L.withToken('/thumb/a?x=1', 't'), '/thumb/a?x=1&token=t');
});

test('effectiveDuration prefers the server over the growing stream', () => {
  assert.equal(L.effectiveDuration({ duration_seconds: 600 }, { duration_seconds: 590 }, 12), 600);
  assert.equal(L.effectiveDuration({}, { duration_seconds: 590 }, 12), 590);
  assert.equal(L.effectiveDuration(null, null, 12), 12);
  assert.equal(L.effectiveDuration(null, null, Infinity), 0);
  assert.equal(L.effectiveDuration(null, null, NaN), 0);
});

test('seek limit and clamping while the stream is still caching', () => {
  const hls = { kind: 'hls', seekableEnd: 100, duration: 600, progress: 0.17 };
  assert.equal(L.seekLimit(hls), 100);
  assert.equal(L.seekLimit({ kind: 'file', seekableEnd: 0, duration: 600 }), 600);
  assert.equal(L.seekLimit(Object.assign({}, hls, { progress: 1 })), 600);
  assert.equal(L.seekLimit({ kind: 'hls', seekableEnd: 0, duration: 600, progress: 0 }), 0);
  // within what is downloaded
  assert.deepEqual(L.clampSeek(50, { duration: 600, limit: 100 }), { time: 50, clamped: false, limit: 100 });
  // beyond: clamp just before the end of what exists
  const r = L.clampSeek(400, { duration: 600, limit: 100 });
  assert.equal(r.clamped, true);
  assert.equal(r.time, 99);
  assert.equal(r.limit, 100);
  // beyond the duration for a file: clamped to the duration, no "still downloading" notice
  assert.deepEqual(L.clampSeek(900, { duration: 600, limit: 600 }), { time: 600, clamped: false, limit: 600 });
  assert.equal(L.clampSeek(-3, { duration: 600, limit: Infinity }).time, 0);
  assert.equal(L.clampSeek(NaN, { duration: 600, limit: 10 }).time, 0);
  assert.equal(L.clampNoticeText(192), 'Cached up to 3:12, the rest is still downloading');
});

test('resume position rule: > 5 s and not within 10 s of the end', () => {
  assert.equal(L.resumePosition(5, 600), 0);
  assert.equal(L.resumePosition(5.5, 600), 5.5);
  assert.equal(L.resumePosition(300, 600), 300);
  assert.equal(L.resumePosition(595, 600), 0);
  assert.equal(L.resumePosition(589, 600), 589);
  assert.equal(L.resumePosition(300, 0), 300);
  assert.equal(L.resumePosition(null, 600), 0);
});

test('stream label and overlay messages', () => {
  assert.equal(L.streamLabel({ state: 'streaming', kind: 'hls', progress: 0.426 }), 'Playing while caching 43%');
  assert.equal(L.streamLabel({ state: 'streaming', kind: 'hls', progress: 1 }), 'Cached');
  assert.equal(L.streamLabel({ state: 'cached', kind: 'file' }), 'From cache');
  assert.equal(L.streamLabel({ state: 'resolving', kind: 'hls' }), 'Preparing stream...');
  assert.equal(L.streamLabel({ state: 'none' }), '');
  assert.equal(L.streamLabel(null), '');
  assert.equal(L.overlayMessage({ playback: { state: 'resolving' } }), 'Finding the video stream...');
  assert.equal(L.overlayMessage({ playback: { state: 'streaming', ready: false } }), 'Starting the stream...');
  assert.equal(L.overlayMessage({ playback: { state: 'streaming', ready: true } }), '');
});

test('playbackError and watchSettled', () => {
  assert.equal(L.playbackError({ playback: { state: 'error', error: 'boom' } }), 'boom');
  assert.equal(L.playbackError({ playback: { state: 'error' } }), 'Playback failed');
  assert.equal(L.playbackError({ playback: { state: 'streaming' } }), null);
  assert.equal(L.watchSettled({ meta_state: 'loading', playback: { state: 'cached' } }), false);
  assert.equal(L.watchSettled({ meta_state: 'ready', playback: { state: 'streaming', kind: 'hls', progress: 0.5 } }), false);
  assert.equal(L.watchSettled({ meta_state: 'ready', playback: { state: 'streaming', kind: 'hls', progress: 0.999 } }), false);
  assert.equal(L.watchSettled({ meta_state: 'ready', playback: { state: 'cached' } }), true);
  assert.equal(L.watchSettled({ meta_state: 'error', playback: { state: 'error' } }), true);
  assert.equal(L.pollDelay({ playback: { ready: false } }), 700);
  assert.equal(L.pollDelay({ playback: { ready: true } }), 1500);
});

test('item, comment, views and cache view models', () => {
  const v = L.itemView({ video_id: 'a', title: 'T', channel: 'C', duration_seconds: 125, view_text: '1K views', published_text: '2 d ago', position_seconds: 50,
    cached: { state: 'partial', variant: '480', progress: 0.5 } });
  assert.equal(v.duration, '2:05');
  assert.equal(v.meta, '1K views · 2 d ago');
  assert.equal(v.resume, 50 / 125);
  assert.deepEqual(v.cache, { label: '480p 50%', cls: 'partial', progress: 0.5 });
  assert.equal(v.thumb, '/thumb/a');
  assert.equal(L.itemView({ video_id: 'a' }).title, 'a');
  assert.equal(L.cacheBadge(null), null);
  assert.equal(L.cacheBadge({ state: 'protected', variant: '720', progress: 1 }).cls, 'protected');
  assert.equal(L.cacheBadge({ state: 'complete', variant: 'audio', progress: 1 }).label, 'audio');
  assert.equal(L.cacheBadge({ state: 'speculative', variant: '360', progress: 1 }).cls, 'complete');
  const c = L.commentView({ author: '', text: 'hi', likes: 1500, is_reply: true, reply_count: 2 });
  assert.deepEqual(c, { id: null, author: 'Anonymous', text: 'hi', likes: '1.5K', time: '', isReply: true, replies: 2 });
  assert.equal(L.viewsLine({ view_count: 1234567, published_text: '3 days ago' }), '1,234,567 views · 3 days ago');
  assert.equal(L.viewsLine(null), '');
});

test('entry view and the entry "Save to library" promotes', () => {
  const e = L.entryView({ id: 'a.480', variant: '480', actual_height: 478, status: 'downloading', progress: 0.3, state: 'partial', size_bytes: 1000 });
  assert.equal(e.label, '478p (requested up to 480p)');
  assert.equal(e.status, 'downloading 30%');
  assert.equal(e.active, true);
  const list = [
    { id: 'a.360', variant: '360', status: 'complete', protected: false },
    { id: 'a.720', variant: '720', status: 'complete', protected: false },
    { id: 'a.480', variant: '480', status: 'downloading', protected: false },
    { id: 'a.audio', variant: 'audio', status: 'complete', protected: true },
  ];
  assert.equal(L.promotableEntry(list).id, 'a.720');
  assert.equal(L.promotableEntry([list[2]]), null);
  assert.equal(L.inLibrary(list), true);
  assert.equal(L.inLibrary(list.slice(0, 3)), false);
});

test('cached playback waits for background comments before stopping its poll', () => {
  const status = { meta_state: 'ready', playback: { state: 'cached' }, comments_loading: true };
  assert.equal(L.watchSettled(status), false);
  status.comments_loading = false;
  assert.equal(L.watchSettled(status), true);
});

test('Restore view picks the snapshot whose query matches the search tab', () => {
  const snaps = [{ id: 3, query: 'cats' }, { id: 2, query: 'Lofi Hip Hop ' }, { id: 1, query: null }];
  assert.equal(L.pickSnapshot(snaps, { kind: 'search', query: 'lofi hip hop' }).id, 2);
  assert.equal(L.pickSnapshot(snaps, { kind: 'search', query: 'unknown' }).id, 3);
  assert.equal(L.pickSnapshot(snaps, { kind: 'home' }).id, 3);
  assert.equal(L.pickSnapshot([], { kind: 'search', query: 'x' }), null);
});

test('status banner: trust first, then setup progress, then errors', () => {
  assert.equal(L.statusBanner(null, null), null);
  assert.equal(L.statusBanner({ phase: 'ready' }, { state: 'ok' }), null);
  const t = L.statusBanner({ phase: 'installing', message: 'x' }, { state: 'needed' });
  assert.equal(t.kind, 'trust');
  assert.equal(t.action, 'Allow');
  assert.match(t.text, /trust its local certificate/);
  const s = L.statusBanner({ phase: 'installing', message: 'Downloading yt-dlp', progress: 0.4 }, { state: 'ok' });
  assert.deepEqual(s, { kind: 'setup', text: 'Setting up tools: Downloading yt-dlp', progress: 0.4, action: null });
  assert.equal(L.statusBanner({ phase: 'starting', message: 'Checking tools' }, null).progress, null);
  assert.deepEqual(L.statusBanner({ phase: 'finding' }, null), { kind: 'setup', text: 'Finding video downloader…', progress: null, action: null });
  assert.equal(L.statusBanner({ phase: 'error', message: 'No network' }, null).action, 'settings');
  assert.equal(L.statusBanner({ phase: 'error', message: 'No network' }, null).kind, 'error');
  assert.equal(L.statusBanner(null, { state: 'failed', detail: 'denied' }).text, 'Could not trust the local certificate: denied');
  assert.equal(L.statusBanner(null, { state: 'installing' }).action, null);
});

test('layout rect rounding and comparison', () => {
  const r = L.roundRect({ x: 176.26, y: 85.74, width: 800.4, height: 600.9 });
  assert.deepEqual(r, { x: 176.5, y: 85.5, w: 800.5, h: 601 });
  assert.equal(L.sameRect(r, { x: 176.5, y: 85.5, w: 800.5, h: 601 }), true);
  assert.equal(L.sameRect(r, null), false);
  assert.equal(L.sameRect(r, Object.assign({}, r, { w: 700 })), false);
});

test('rules: model round trip keeps untouched durations exact and validates', () => {
  const orig = { id: 'r1', name: 'Docs', enabled: true, match: { channels: ['A'], channels_only: true, title_keywords: ['x'], min_duration_seconds: 125, max_duration_seconds: null }, trigger: 'first_play', quality: '480', retention_days: 7 };
  const m = L.ruleToModel(orig);
  assert.equal(m.min, '2.08');
  let { errors, payload } = L.rulesValidate([m]);
  assert.equal(errors.length, 0);
  assert.equal(payload[0].match.min_duration_seconds, 125, 'unchanged minutes keep the original seconds');
  assert.equal(payload[0].id, 'r1');
  m.min = '3';
  assert.equal(L.rulesValidate([m]).payload[0].match.min_duration_seconds, 180);
  m.max = '1';
  assert.match(L.rulesValidate([m]).errors[0].text, /min duration is larger/);
  const n = L.newRuleModel();
  n.name = '  ';
  n.retention = '-1';
  const v = L.rulesValidate([n]);
  assert.equal(v.errors.length, 2);
  n.name = 'ok'; n.retention = '4';
  assert.equal('id' in L.rulesValidate([n]).payload[0], false);
  const before = L.rulesSnapshot([m]);
  m.name = 'renamed';
  assert.notEqual(L.rulesSnapshot([m]), before);
  m.channels = ''; m.min = '3'; m.max = '';
  assert.equal(L.rulesValidate([m]).errors.length, 0, 'an empty channel list with only-listed is valid (matches nothing)');
});

test('settings patch only carries what changed and converts GB', () => {
  const F = L.SETTINGS_FIELDS;
  const orig = { max_disk_bytes: 20 * 1073741824, min_free_bytes: 10 * 1073741824, download_concurrency: 2, prefetch_bandwidth_kbps: 0, auto_prefetch: true, watch_height: 720, warm_tabs: 3, hibernate_after_secs: 120, feed_refresh_minutes: 45, comments_ttl_hours: 24, search_ttl_hours: 2, metadata_ttl_days: 21 };
  const values = {};
  for (const f of F) values[f.key] = L.settingToInput(f, orig[f.key]);
  assert.equal(values.max_disk_bytes, '20');
  assert.equal(values.watch_height, '720');
  assert.equal(values.auto_prefetch, true);
  assert.deepEqual(L.settingsPatch(F, orig, values), { patch: {} });
  values.max_disk_bytes = '35.5'; values.warm_tabs = '5'; values.auto_prefetch = false; values.watch_height = '1080';
  assert.deepEqual(L.settingsPatch(F, orig, values), { patch: { max_disk_bytes: Math.round(35.5 * 1073741824), warm_tabs: 5, auto_prefetch: false, watch_height: 1080 } });
  values.warm_tabs = '99';
  assert.match(L.settingsPatch(F, orig, values).error, /at most 12/);
  values.warm_tabs = '2.5';
  assert.match(L.settingsPatch(F, orig, values).error, /whole number/);
  values.warm_tabs = '';
  assert.equal(L.settingsPatch(F, orig, values).key, 'warm_tabs');
  values.warm_tabs = '3'; values.hibernate_after_secs = '1';
  assert.match(L.settingsPatch(F, orig, values).error, />= 5/);
  assert.deepEqual(F.filter((f) => ['watch_height', 'warm_tabs', 'hibernate_after_secs', 'auto_prefetch'].includes(f.key)).length, 4);
});

test('library helpers: filter, counts and disk meters', () => {
  const es = [
    { id: 'a.360', title: 'Rust talk', channel: 'Labs', state: 'complete', status: 'complete' },
    { id: 'b.480', title: 'Piano', channel: 'Hours', state: 'partial', status: 'downloading' },
    { id: 'c.360', title: 'X', state: 'speculative', status: 'failed' },
  ];
  assert.equal(L.entryMatches(es[0], 'all', 'rust'), true);
  assert.equal(L.entryMatches(es[0], 'all', 'piano'), false);
  assert.equal(L.entryMatches(es[1], 'active', ''), true);
  assert.equal(L.entryMatches(es[2], 'failed', ''), true);
  assert.equal(L.entryMatches(es[2], 'complete', ''), false);
  assert.deepEqual(L.libraryCounts(es), { all: 3, speculative: 1, partial: 1, complete: 1, protected: 0, active: 1, failed: 1, link: 0 });
  const G = 1073741824;
  const m = L.diskMeters({ cache_bytes: 10 * G, library_bytes: 5 * G, max_disk_bytes: 20 * G, free_bytes: 5 * G, min_free_bytes: 10 * G });
  assert.equal(m[0].text, '10.0 GiB of 20.0 GiB');
  assert.equal(m[0].fraction, 0.5);
  assert.equal(m[0].warn, false);
  assert.equal(m[2].warn, true, 'free space below the minimum is flagged');
  assert.equal(L.diskMeters({ cache_bytes: 0, library_bytes: 0, max_disk_bytes: 0, free_bytes: null })[2].text, '-');
});

/* ---- local playback window: original time = offset + window time ---- */

const win = (extra) => Object.assign({ offset: 348, until: 360, complete: false }, extra);

test('window time maps to the original timeline and back', () => {
  assert.equal(L.toOriginal(win(), 5), 353);
  assert.equal(L.toWindow(win(), 353), 5);
  assert.equal(L.toWindow(win(), 340), 0, 'never negative');
  assert.equal(L.toOriginal(null, 12), 12, 'ordinary sources are not offset');
  assert.equal(L.toOriginal(win(), NaN), 348);
  assert.equal(L.windowOffset({ offset: -3 }), 0);
  for (const t of [348, 350.5, 400, 7200]) assert.equal(L.toOriginal(win(), L.toWindow(win(), t)), t);
});

test('the playable limit of a window is original time, the full duration once complete', () => {
  assert.equal(L.windowLimit(win(), 900), 360);
  assert.equal(L.windowLimit(win({ complete: true }), 900), 900);
  assert.equal(L.windowLimit(win({ until: undefined }), 900), 348);
  assert.equal(L.windowLimit(null, 900), 0);
});

test('a seek inside the prepared window is a window-time seek, anything else prepares near the target', () => {
  assert.deepEqual(L.seekPlan(win(), 353, 900), { kind: 'window', original: 353, time: 5 });
  assert.equal(L.seekPlan(win(), 359.5, 900).kind, 'prepare', 'too close to the prepared end');
  assert.equal(L.seekPlan(win(), 359, 900).kind, 'window');
  assert.deepEqual(L.seekPlan(win(), 100, 900), { kind: 'prepare', original: 100, target: 100 }, 'before the window start');
  assert.deepEqual(L.seekPlan(win(), 600, 900), { kind: 'prepare', original: 600, target: 600 }, 'beyond the prepared end');
  // A complete window reaches the end of the video, so every later position is inside it.
  assert.deepEqual(L.seekPlan(win({ complete: true }), 880, 900), { kind: 'window', original: 880, time: 532 });
  assert.equal(L.seekPlan(win({ complete: true }), 340, 900).kind, 'prepare');
  assert.equal(L.seekPlan(win({ complete: true }), 5000, 900).original, 900, 'clamped to the duration');
  assert.equal(L.seekPlan(win({ offset: 0, complete: true }), -4, 900).original, 0);
  assert.deepEqual(L.seekPlan(null, 77, 900), { kind: 'window', original: 77, time: 77 });
});

test('a local status is attached only when its window covers the resume target', () => {
  const status = (extra) => Object.assign({ local: true, ready: true, progress: 0, offset_seconds: 348, prepared_until: 356, prepared_seconds: 8, mode: 'encode' }, extra);
  assert.equal(L.localReady(status(), 353), true, 'ready as soon as the window covers the target, not after a prefix from 0');
  assert.equal(L.localReady(status({ prepared_until: 352 }), 353), false);
  assert.equal(L.localReady(status({ ready: false }), 353), false);
  assert.equal(L.localReady(status(), 100), false, 'the window starts after the target');
  assert.equal(L.localReady(status({ window_complete: true, progress: 1 }), 900), true);
  // A backend that predates windows prepares from zero: wait for the prefix as before.
  const legacy = { local: true, ready: true, progress: 0, prepared_seconds: 100 };
  assert.equal(L.localReady(legacy, 353), false);
  assert.equal(L.localReady(Object.assign({}, legacy, { prepared_seconds: 355 }), 353), true);
  assert.equal(L.localReady(legacy, 0), true);
});

test('a status whose window cannot serve the resume target needs another prepare', () => {
  const status = (extra) => Object.assign({ local: true, ready: true, offset_seconds: 348, prepared_until: 356, mode: 'encode' }, extra);
  assert.equal(L.localFits(status(), 353), true);
  assert.equal(L.localFits(status(), 360), true, 'a running encode will reach it');
  assert.equal(L.localFits(status(), 400), false);
  assert.equal(L.localFits(status(), 100), false);
  assert.equal(L.localFits(status({ mode: 'remux', offset_seconds: 0, prepared_until: 5 }), 400), true, 'stream copy reaches any position quickly');
  assert.equal(L.localFits(status({ window_complete: true }), 800), true);
  assert.equal(L.localFits({ local: true, ready: true }, 800), true, 'older backend');
  assert.equal(L.localFits({ kind: 'file' }, 800), true);
});

test('a stop carries its session generation, also when it is retried', async () => {
  const calls = [];
  let fail = true;
  const stops = L.stopBarrier((id, generation) => { calls.push([id, generation]); if (fail) { fail = false; return Promise.reject(new Error('busy')); } return Promise.resolve(); });
  stops.queue('video.720', 7).catch(() => {});
  await stops.wait('video.720');
  assert.deepEqual(calls, [['video.720', 7], ['video.720', 7]], 'the retry keeps the generation of the session it stops');
  await stops.queue('video.720', 9);
  assert.deepEqual(calls[2], ['video.720', 9]);
});

test('a queued stop keeps the generation it was queued with, not a later stop\'s', async () => {
  const calls = [];
  const gates = [];
  const stops = L.stopBarrier((id, generation) => { calls.push([id, generation]); return new Promise(resolve => gates.push(resolve)); });
  const tick = () => new Promise(resolve => setImmediate(resolve));
  const first = stops.queue('v.720', 4);
  const second = stops.queue('v.720', 8);   // queued while the first is still in flight
  await tick();
  gates[0]();
  await first;
  await tick();
  gates[1]();
  await second;
  assert.deepEqual(calls, [['v.720', 4], ['v.720', 8]]);
  // A stop queued behind slower ones must still use its own value when it finally runs.
  const slow = [];
  const lazy = L.stopBarrier((id, generation) => { calls.push(['lazy', generation]); return new Promise(resolve => slow.push(resolve)); });
  const a = lazy.queue('w', 1);
  const b = lazy.queue('w', 2);
  const c = lazy.queue('w', 3);
  await tick(); slow[0](); await a; await tick(); slow[1](); await b; await tick(); slow[2](); await c;
  assert.deepEqual(calls.slice(2), [['lazy', 1], ['lazy', 2], ['lazy', 3]]);
});

test('the seek debounce is 250 ms and a superseded or abandoned seek never fires', () => {
  assert.equal(L.SEEK_DEBOUNCE_MS, 250);
  const c = { seekTarget: 500 };
  assert.equal(L.seekDue(c, c, 500), true);
  assert.equal(L.seekDue(c, c, 400), false, 'a newer seek changed the target');
  c.seekTarget = null;
  assert.equal(L.seekDue(c, c, 500), false, 'cleared by commitSeek / prepareLocalPlayback');
  assert.equal(L.seekDue({ seekTarget: 500 }, {}, 500), false, 'another video is on screen');
  assert.equal(L.seekDue(null, null, 500), false);
});

test('window restarts are capped at three per session and never overlap', () => {
  const c = {};
  assert.equal(L.MAX_LOCAL_RESTARTS, 3);
  for (let i = 0; i < 3; i++) { assert.equal(L.mayRestartLocal(c), true); c.localRestarts = (c.localRestarts || 0) + 1; }
  assert.equal(L.mayRestartLocal(c), false, 'cap reached');
  assert.equal(L.mayRestartLocal({ localRestarts: 1, localRestarting: true }), false, 'one restart at a time');
  assert.equal(L.mayRestartLocal({ localRestarts: 2 }), true);
});

test('awaitingFrame holds the spinner until a frame is shown after the resume seek', () => {
  const ready = { readyState: 4, seeking: false, videoWidth: 640 };
  const base = { awaitingFrame: true, sourceSet: true, resumeDone: true };
  assert.equal(L.frameSettled(base, ready), true);
  assert.equal(L.frameSettled({ ...base, awaitingFrame: false }, ready), false, 'nothing to settle');
  assert.equal(L.frameSettled({ ...base, sourceSet: false }, ready), false);
  assert.equal(L.frameSettled({ ...base, resumeDone: false }, ready), false, 'resume seek pending');
  assert.equal(L.frameSettled(base, { ...ready, seeking: true }), false);
  assert.equal(L.frameSettled(base, { ...ready, readyState: 1 }), false, 'metadata only');
  assert.equal(L.frameSettled(base, { readyState: 2, seeking: false, videoWidth: 0 }), false, 'no frame size yet');
  assert.equal(L.frameSettled(base, { readyState: 3, seeking: false, videoWidth: 0 }), true, 'audio-only is playable');
  // Spinner: buffering shows it while playing; a paused player still spins until the first frame.
  assert.equal(L.showSpinner({ buffering: true }, false), true);
  assert.equal(L.showSpinner({ buffering: true }, true), false);
  assert.equal(L.showSpinner({ buffering: true, awaitingFrame: true }, true), true);
  assert.equal(L.showSpinner({ buffering: false, awaitingFrame: true }, true), false);
});

test('failure view: one title, a reason sentence, and retry only where it can help', () => {
  const dead = ['unavailable', 'auth_restricted', 'geo_age', 'live_stream', 'format_unavailable', 'tools_missing', 'offline'];
  for (const reason of dead) {
    const v = L.failureView(reason);
    assert.equal(v.title, "Couldn't start this video");
    assert.equal(v.retryable, false, reason);
    assert.ok(v.detail.length > 10);
  }
  for (const reason of ['transport_retryable', 'length_probe_failed', 'no_first_bytes_timeout', 'helper_exit', 'disk_space', 'busy', 'cancelled', 'start_stalled', 'unknown']) {
    assert.equal(L.failureView(reason).retryable, true, reason);
  }
  assert.notEqual(L.failureView('unavailable').detail, L.failureView('auth_restricted').detail);
  // Unknown categories degrade to the generic retryable message; the service flag wins over the table.
  assert.equal(L.failureView('from-the-future').reason, 'unknown');
  assert.equal(L.failureView('transport_retryable', false).retryable, false);
});

test('playbackFailure maps an error status and never shows technical advice or raw helper text', () => {
  const status = { playback: { state: 'error', reason: 'unavailable', retryable: false, error: 'ERROR: x https://rr1.example.com/videoplayback' } };
  const f = L.playbackFailure(status);
  assert.deepEqual([f.reason, f.retryable], ['unavailable', false]);
  const all = ['unavailable', 'auth_restricted', 'geo_age', 'live_stream', 'format_unavailable', 'transport_retryable', 'length_probe_failed', 'no_first_bytes_timeout',
      'resolve_timeout', 'helper_exit', 'disk_space', 'busy', 'tools_pending', 'tools_missing', 'offline', 'cancelled', 'start_stalled', 'media_error', 'engine_unsupported', 'unknown'];
  for (const reason of all) {
    const text = JSON.stringify(L.failureView(reason));
    assert.ok(!/diagnostic|yt-dlp|ffmpeg|https?:/i.test(text), `${reason}: ${text}`);
  }
  assert.equal(L.playbackFailure({ playback: { state: 'streaming' } }), null);
  assert.equal(L.playbackFailure(null), null);
  // A failure without a reason from an older service still yields a retryable generic message.
  assert.deepEqual([L.playbackFailure({ playback: { state: 'error' } }).reason, L.playbackFailure({ playback: { state: 'error' } }).retryable], ['unknown', true]);
});

test('the start watchdog ends an endless spinner but leaves cached, errored and local playback alone', () => {
  const now = 1_000_000;
  const waiting = { playback: { state: 'resolving', ready: false } };
  assert.equal(L.startStalled(now - 1000, now, waiting), false);
  assert.equal(L.startStalled(now - L.START_WATCHDOG_MS - 1, now, waiting), true);
  assert.equal(L.startStalled(now - 5000, now, waiting, 4000), true);
  for (const playback of [{ state: 'cached' }, { state: 'error' }, { state: 'streaming', ready: true }, { local: true, state: 'resolving' }]) {
    assert.equal(L.startStalled(now - L.START_WATCHDOG_MS - 1, now, { playback }), false, JSON.stringify(playback));
  }
  assert.equal(L.startStalled(0, now, waiting), false);
});

test('local playback failures are classified from the status text, not left as unknown', () => {
  const view = (playback) => L.playbackFailure({ playback: Object.assign({ state: 'error' }, playback) });
  assert.equal(view({ local: true, error: 'ffmpeg exited with status 1' }).reason, 'helper_exit');
  assert.equal(view({ local: true, error: 'No space left on device' }).reason, 'disk_space');
  assert.equal(view({ local: true, error: 'Invalid data found when processing input' }).reason, 'media_error');
  assert.equal(view({ error: 'something odd' }).reason, 'unknown');
  assert.equal(view({ reason: 'geo_age', local: true, error: 'x' }).reason, 'geo_age', 'a service category wins');
});

test('redactDetail strips urls, emails, paths with spaces and tokens and bounds the length', () => {
  const out = L.redactDetail('fetch https://h.example.com/a?sig=1 for bob@example.com at /srv/someone/My Movie/x.mp4 key=abc ' + 'z'.repeat(40) + ' tail');
  for (const leaked of ['example', 'bob', 'someone', 'Movie', 'abc', 'zzzz']) assert.ok(!out.includes(leaked), leaked + ' leaked: ' + out);
  assert.ok(out.includes('fetch') && out.includes('tail'), out);
  assert.equal(L.redactDetail('x'.repeat(1000)).length <= 300, true);
  assert.equal(L.redactDetail(null), '');
});

test('the start watchdog outlasts the service worst case and follows the reported budget', () => {
  const now = 10_000_000;
  // Rust StreamTuning::worst_case_start() with defaults is ~1118 s.
  assert.ok(L.START_WATCHDOG_MS > 1_118_000);
  const waiting = { playback: { state: 'resolving', ready: false } };
  assert.equal(L.startStalled(now - 1_118_000, now, waiting), false);
  const budgeted = { playback: { state: 'resolving', ready: false, start_budget_ms: 60_000 } };
  assert.equal(L.startStalled(now - 70_000, now, budgeted), false);
  assert.equal(L.startStalled(now - 95_000, now, budgeted), true);
});

test('watch tabs keep player identity instead of a hibernation moon', () => {
  assert.equal(L.tabLeadKind({face:'watch', state:'sleeping', kind:'other'}), 'play');
  assert.equal(L.tabLeadKind({face:'watch', state:'watch', kind:'other'}), 'play');
  assert.equal(L.tabLeadKind({face:'yt', state:'sleeping', kind:'channel'}), 'channel');
  assert.equal(L.tabLeadKind({face:'yt', state:'sleeping', kind:'search'}), 'search');
  assert.equal(L.tabLeadKind({face:'yt', state:'restoring', kind:'home'}), 'spin');
  assert.equal(L.tabLeadKind({face:'yt', state:'live', kind:'home'}), 'browse');
});

test('offscreen active tab direction follows both layout orientations', () => {
  const view = {top:10, bottom:210, left:10, right:260, width:250, height:200};
  assert.equal(L.offscreenTabDirection(view, {top:-40,bottom:9,left:20,right:160,width:140,height:49}, true), 'up');
  assert.equal(L.offscreenTabDirection(view, {top:212,bottom:245,left:20,right:160,width:140,height:33}, true), 'down');
  assert.equal(L.offscreenTabDirection(view, {top:20,bottom:53,left:-30,right:11,width:41,height:33}, false), 'left');
  assert.equal(L.offscreenTabDirection(view, {top:20,bottom:53,left:261,right:300,width:39,height:33}, false), 'right');
  assert.equal(L.offscreenTabDirection(view, {top:20,bottom:53,left:20,right:160,width:140,height:33}, true), null);
});

test('switching away before the first decoded frame never creates a floating ghost player', () => {
  const pending = {sourceSet:false, started:false, background:false};
  assert.equal(L.watchLeavePolicy(pending, {background_playback:true}, 0, false, false), 'discard-loading');
  const fetching = {...pending, sourceSet:true};
  assert.equal(L.watchLeavePolicy(fetching, {background_playback:true}, 1, false, false), 'discard-loading');
  assert.equal(L.miniVideoVisible({...fetching, background:true}, 0, false), false);
  assert.equal(L.miniVideoVisible({...fetching, background:true, started:true}, 4, false), true);
  assert.equal(L.miniVideoVisible({...fetching, background:true, started:true}, 4, true), false);
});

test('leaving a playing tab pauses unless background playback or PiP was allowed', () => {
  const started = {sourceSet:true, started:true, background:false};
  assert.equal(L.watchLeavePolicy(started, {background_playback:false}, 4, false, false), 'pause');
  assert.equal(L.watchLeavePolicy(started, {}, 4, false, false), 'pause');
  assert.equal(L.watchLeavePolicy(started, {background_playback:true}, 4, false, false), 'continue');
  assert.equal(L.watchLeavePolicy(started, {background_playback:false}, 4, true, false), 'continue');
  assert.equal(L.watchLeavePolicy(started, {background_playback:false}, 0, false, true), 'continue');
});

test('video-tab cache indicators reflect actual download availability, not tab sleep', () => {
  const tab = {face:'watch', video_id:'abcdefghijk', state:'watch'};
  let indicator = L.tabMediaIndicator({...tab, media_cache:{state:'missing'}});
  assert.deepEqual([indicator.label, indicator.icon, indicator.state], ['↓','download','missing']);
  assert.match(indicator.description, /not downloaded/i);
  assert.equal(L.tabLeadKind({...tab, media_cache:{state:'missing'}}), 'download');

  indicator = L.tabMediaIndicator({...tab, media_cache:{state:'queued'}});
  assert.deepEqual([indicator.label, indicator.icon], ['…','download']);

  indicator = L.tabMediaIndicator({...tab, media_cache:{state:'downloading', progress_percent:47}});
  assert.deepEqual([indicator.label, indicator.icon], ['47%','download']);
  indicator = L.tabMediaIndicator({...tab, media_cache:{state:'downloading', progress_percent:0}});
  assert.equal(indicator.label, 'DL');

  indicator = L.tabMediaIndicator({...tab, media_cache:{state:'cached', variant:'720'}});
  assert.deepEqual([indicator.label, indicator.icon], ['✓','play']);
  assert.match(indicator.description, /720p/);
  indicator = L.tabMediaIndicator({...tab, media_cache:{state:'cached', variant:'audio'}});
  assert.deepEqual([indicator.label,indicator.icon,indicator.state], ['A','music','audio']);
  assert.match(indicator.description, /Only audio is cached/);

  indicator = L.tabMediaIndicator({...tab, media_cache:{state:'failed'}});
  assert.deepEqual([indicator.label,indicator.icon], ['!','alert']);
  assert.equal(L.tabMediaIndicator({...tab, video_id:null}), null);
  assert.equal(L.tabMediaIndicator({face:'yt',state:'sleeping',video_id:'abcdefghijk'}), null);
  assert.equal(L.tabLeadKind({face:'yt',state:'sleeping',kind:'channel'}), 'channel');
});

test('media availability is refreshed even when tab revision does not change', () => {
  const tab = {id:5,face:'watch',video_id:'abcdefghijk',media_cache:{state:'missing'}};
  const snapshot = L.tabMediaFingerprint([tab]);
  assert.notEqual(snapshot,L.tabMediaFingerprint([{...tab,media_cache:{state:'queued'}}]));
  assert.notEqual(snapshot,L.tabMediaFingerprint([{...tab,media_cache:{state:'downloading',progress_percent:12}}]));
  assert.notEqual(snapshot,L.tabMediaFingerprint([{...tab,media_cache:{state:'cached',variant:'720'}}]));
  assert.equal(snapshot,L.tabMediaFingerprint([tab]));
  assert.equal(L.tabMediaFingerprint([{id:4,face:'yt',state:'sleeping'}]), '');
});

test('manual seek waits for metadata and for the specific target, not just a duration', () => {
  assert.deepEqual(L.manualSeekReadiness({ readyState: 0, get seekable() { throw Error('too early'); } }, 20),
    { reason: 'metadata_not_ready' });
  const media = { readyState: 1, duration: 30, seekable: { length: 0 } };
  assert.deepEqual(L.manualSeekReadiness(media, 20), { reason: 'no_seekable_range' });
  media.seekable = { length: 2, start: i => [0, 23][i], end: i => [10, 30][i] };
  assert.deepEqual(L.manualSeekReadiness(media, 20), { reason: 'target_outside_seekable_ranges' });
  assert.deepEqual(L.manualSeekReadiness(media, 27), { time: 27 });
  assert.deepEqual(L.manualSeekReadiness(media, 35), { reason: 'target_outside_seekable_ranges' });
  assert.deepEqual(L.manualSeekReadiness(media, 35, true), { time: 30 });
  const completed = { readyState: 1, duration: 9.9, seekable: {
    length: 2, start: i => [0, 5][i], end: i => [3, 9.89][i],
  } };
  assert.deepEqual(L.manualSeekReadiness(completed, 10, false, 9.9), { time: 9.89 });
  assert.deepEqual(L.manualSeekReadiness(completed, 10, false, 10), { reason: 'target_outside_seekable_ranges' });
  assert.deepEqual(L.manualSeekReadiness(completed, 10), { reason: 'target_outside_seekable_ranges' });
  assert.deepEqual(L.manualSeekReadiness(completed, 9.8, false, 10.25), { reason: 'target_outside_seekable_ranges' });
  assert.deepEqual(L.manualSeekReadiness(completed, 9.8, false, 9.9), { time: 9.89 });
  assert.deepEqual(L.manualSeekReadiness(completed, 4), { reason: 'target_outside_seekable_ranges' });
  assert.deepEqual(L.manualSeekReadiness({ ...completed, duration: 11 }, 11, false, 11),
    { reason: 'target_outside_seekable_ranges' });
});
