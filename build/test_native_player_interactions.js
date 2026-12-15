'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const L = require('../ui/lib.js');

const fixture = fs.readFileSync(path.join(__dirname, 'native-player-interactions.js'), 'utf8');
test('native player fixture uses real API schemas, valid ids, blob media, and observes routing', () => {
  assert.match(fixture, /__muninnNativePlayerInteractions/);
  assert.match(fixture, /async function runNativePlayerInteractions/);
  assert.match(fixture, /requires playlistId and local mediaBase64/);
  const ids = [...fixture.matchAll(/'((?:Sm0keVid\d{3}))'/g)].map(match => match[1]);
  assert.ok(ids.length >= 3);
  for (const id of new Set(ids)) assert.match(id, /^[A-Za-z0-9_-]{11}$/, `${id} must be 11 characters at runtime`);
  assert.match(fixture, /Uint8Array\.from\(atob/);
  assert.match(fixture, /new Blob\(\[mediaBytes\], \{type:'video\/mp4'\}\)/);
  assert.match(fixture, /M\.invoke\('tab_open_video',\{id:tabId,video_id:videoId,playlist:/);
  assert.match(fixture, /await M\.activateTab\(tabId\)/, 'activate the production watch tab before keyboard interactions');
  assert.match(fixture, /document\.querySelector\('#view-watch'\)/, 'theatre regression must target the production #view-watch root');
  assert.match(fixture, /theatre\.classList\.contains\('theatre'\) !== theaterBefore/, 'theatre regression must preserve the toggle assertion');
  assert.doesNotMatch(fixture, /document\.querySelector\('\.watch'\)/, 'do not select the tab chrome .watch button as the theatre root');
  assert.match(fixture, /M\.api = async function fixtureApi/);
  assert.match(fixture, /\/api\/watch\//);
  assert.match(fixture, /\/api\/playlist\?/);
  assert.match(fixture, /new URL\(path, M\.origin\)/, 'fixture must parse the real playlist request query');
  assert.match(fixture, /searchParams\.get\('video'\)/);
  assert.match(fixture, /queueIds\.indexOf\(requestedVideo\)/);
  assert.match(fixture, /active_index: activeIndex/, 'active_index must be the matching zero-based queue index');
  assert.match(fixture, /second-video queue request returns zero-based index 1/);
  assert.match(fixture, /third-video queue request returns zero-based index 2/);
  assert.match(fixture, /\/api\/video\/\' \+ activeId/);
  assert.match(fixture, /playback:\{ready:true,state:'ready',kind:'file'/);
  assert.doesNotMatch(fixture, /HTMLMediaElement\.prototype|\.src\s*=/, 'production source attachment must initialize player state');
  for (const key of ['J','L','k','T']) assert.ok(fixture.includes("key('"+key+"')"), `missing ${key} event`);
  assert.match(fixture, /activeVideo\.dispatchEvent\(new Event\('ended'\)\)/);
  assert.match(fixture, /currentPlayer = async expectedId/);
  assert.match(fixture, /tab\?\.video_id===expectedId/);
  assert.match(fixture, /key\('N',document\.body,false,\{shiftKey:true\}\)/);
  assert.match(fixture, /key\('P',document\.body,false,\{shiftKey:true\}\)/);
  assert.match(fixture, /ended on current third mounted player/);
  assert.match(fixture, /previous queue control routes second id/);
  assert.match(fixture, /queueIds\[1\].*playlist\?\.index===2/);
  assert.match(fixture, /queueIds\.some\(id => !\/\^\[A-Za-z0-9_-\]\{11\}\$\//);
  assert.match(fixture, /queueIds\[2\].*playlist\?\.index===3/);
  assert.match(fixture, /M\.invoke = async function observeInvoke/);
  assert.match(fixture, /queueButton\.click\(\)/);
  assert.match(fixture, /M\.api = originalApi/);
  assert.doesNotMatch(fixture, /M\.watch\.[A-Za-z_$]+\s*=/, 'must not monkeypatch player actions');
});

test('native fixture substitutes validated synthetic media before attachment and restores hooks', async () => {
  const origin = 'http://127.0.0.1:47871';
  const blobUrl = `blob:${origin}/native-test`;
  const revoked = [];
  class FixtureURL extends URL {
    static createObjectURL(blob) {
      assert.equal(blob.type, 'video/mp4');
      assert.equal(blob.size, 1);
      return blobUrl;
    }
    static revokeObjectURL(url) { revoked.push(url); }
  }
  const stop = new Error('stop after checking fixture transport');
  const api = async () => assert.fail('synthetic request escaped fixture');
  const invoke = async () => {};
  const M = {
    L: { ...L }, origin, settings: {}, api, invoke, watch: {},
    async newTab() {
      for (const [index, id] of ['Sm0keVid001', 'Sm0keVid002', 'Sm0keVid003'].entries()) {
        if (index) await this.invoke('tab_open_video', {video_id: id});
        const { playback } = await this.api('POST', `/api/watch/${id}?client=test-client&seq=${index + 1}`);
        assert.equal(playback.url_path, `/media/native-smoke-${id}`);
        assert.equal(this.L.mediaUrl(playback, origin, 'test-token'), blobUrl);
        assert.equal(this.L.mediaUrl({ ...playback, ready: false }, origin, 'test-token'), null);
        const other = { ...playback, url_path: `${playback.url_path}-other` };
        assert.equal(this.L.mediaUrl(other, origin, 'test-token'), L.mediaUrl(other, origin, 'test-token'));
        const otherOrigin = 'http://localhost:47871';
        assert.equal(this.L.mediaUrl(playback, otherOrigin, 'test-token'), L.mediaUrl(playback, otherOrigin, 'test-token'));
      }
      throw stop;
    },
  };
  const window = {Muninn: M};
  vm.runInNewContext(fixture, {window, URL: FixtureURL, Blob, atob});
  await assert.rejects(window.__muninnNativePlayerInteractions({playlistId:'native-fixture-list',mediaBase64:'AA=='}), error => error === stop);
  assert.equal(M.L.mediaUrl, L.mediaUrl);
  assert.equal(M.api, api);
  assert.equal(M.invoke, invoke);
  assert.deepEqual(revoked, [blobUrl]);
});
