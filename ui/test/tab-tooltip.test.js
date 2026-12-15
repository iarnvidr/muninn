'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const L = require('../lib.js');

test('tab tooltip is title and optional channel', () => {
  const title = 'A title (with parentheses)';
  assert.equal(L.tabTooltip(title), title);
  assert.equal(L.tabTooltip(title, '  Channel Name '), title + ' — Channel Name');
});

test('restored titleless tabs hydrate locally offline, then backfill once per miss with a shared cap', async () => {
  const rows = Array.from({length: 12}, (_, id) => ({
    face: 'watch', video_id: String(id), media_cache: {state: 'missing'},
  }));
  const localCalls = [], remoteCalls = [];
  let online = false, running = 0, peak = 0;
  const turn = () => new Promise(resolve => setImmediate(resolve));
  const backfill = L.tabTitleBackfill({
    online: () => online,
    changed: () => backfill.hydrate(rows),
    local: async id => {
      localCalls.push(id);
      return Number(id) < 4 ? {meta: {title: `Saved ${id}`}} : {};
    },
    remote: async id => {
      remoteCalls.push(id);
      peak = Math.max(peak, ++running);
      await turn();
      running--;
      return id === '11' ? {} : {meta: {title: `Fetched ${id}`}};
    },
  });
  backfill.hydrate(rows);
  await turn();
  assert.equal(localCalls.length, 12);
  assert.deepEqual(remoteCalls, []);
  const row = rows[0];
  const title = L.tabTitle(row, backfill.title(row.video_id));
  assert.equal(title, 'Saved 0');
  assert.equal(L.tabTooltip(title, backfill.channel(row.video_id)), 'Saved 0');
  online = true;
  for (let i = 0; i < 10; i++) {
    backfill.hydrate([...rows, ...rows]);
    await turn();
  }
  assert.equal(peak, 3);
  assert.deepEqual(remoteCalls, rows.slice(4).map(row => row.video_id));
  assert.equal(L.tabTitle(rows[11], backfill.title('11')), 'Title not loaded yet');
});


test('busy backfill retries from a cooldown, not from renders', async () => {
  const row = {face: 'watch', video_id: 'abcdefghijk'};
  let requests = 0, retry;
  const backfill = L.tabTitleBackfill({
    online: () => true,
    changed() {},
    local: async () => ({}),
    remote: async () => { requests++; return requests === 1 ? {retryable: true} : {}; },
    delay: () => new Promise(resolve => { retry = resolve; }),
  });
  backfill.hydrate([row]);
  await new Promise(resolve => setImmediate(resolve));
  backfill.hydrate([row]);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(requests, 1);
  retry();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(requests, 2);
});

test('automatic transport recovery does not reset the title retry budget', async () => {
  const row = {face: 'watch', video_id: 'abcdefghijk'};
  const tick = () => new Promise(resolve => setImmediate(resolve));
  let requests = 0, online = true;
  const delays = [];
  const backfill = L.tabTitleBackfill({
    online: () => online,
    local: async () => ({}),
    remote: async () => { requests++; throw {status: 0}; },
    changed() {},
    delay: () => new Promise(resolve => delays.push(resolve)),
  });
  backfill.hydrate([row]);
  await tick();
  for (let i = 0; i < 2; i++) {
    backfill.reconnect();
    delays.shift()();
    await tick();
  }
  online = false;
  delays.shift()();
  await tick();
  assert.equal(requests, 3);
  online = true;
  backfill.reconnect();
  await tick();
  backfill.reconnect();
  backfill.hydrate([row]);
  await tick();
  assert.equal(requests, 4);
  assert.equal(delays.length, 0);
});
