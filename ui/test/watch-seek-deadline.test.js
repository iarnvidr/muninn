'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../watch.js'), 'utf8');
function watchFunction(name) {
  const start = source.indexOf(`  function ${name}(`);
  assert.notEqual(start, -1);
  const end = source.indexOf('\n  }', start);
  assert.notEqual(end, -1);
  return source.slice(start, end + 4);
}

for (const [label, clocks] of [
  ['after the deadline', [1001]],
  ['while the deadline passes during handling', [999, 1001]],
]) {
  test(`retained HLS End ignores a cached Watch response ${label}`, () => {
    const seek = { toEnd: true, target: 45, deadline: 1000 };
    const cur = { manualSeek: seek, kind: 'hls', sourceSet: true, playbackEntry: 'same-entry',
      status: { playback: { entry_id: 'same-entry', kind: 'file', state: 'cached', ready: true } } };
    let expiration;
    const times = [...clocks];
    const noHandoff = () => assert.fail('expired seek reached an attachment or native readiness path');
    vm.runInNewContext([
      watchFunction('refreshCompletedCopyForSeek'), watchFunction('advanceSeek'), 'advanceSeek(cur);',
    ].join('\n'), {
      cur, Date: { now: () => times.length ? times.shift() : 1001 },
      seekPlaybackFailed: () => false, L: { fmtClock: String },
      attachCompletedCopyForSeek: noHandoff, endTarget: noHandoff, waitForSeek: noHandoff,
      expireSeek: (c, request, reason) => {
        assert.equal(c, cur);
        assert.equal(request, seek);
        expiration = reason;
        c.manualSeek = null;
      },
    });
    assert.equal(expiration, 'readiness_timeout');
    assert.equal(cur.manualSeek, null);
    assert.equal(cur.kind, 'hls');
  });
}
