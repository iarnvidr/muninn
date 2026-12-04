'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const L = require('../lib.js');

test('tab tooltip keeps ordinary media states quiet and marks attention states on new lines', () => {
  const title = 'A title (with parentheses)';
  const watch = { face: 'watch', video_id: 'abcdefghijk', state: 'watch' };
  const tooltip = (tab, media, sleeping = false) => L.tabTooltip(title, tab, media, sleeping);
  for (const media of [
    L.tabMediaIndicator({...watch, media_cache:{state:'cached',variant:'720'}}),
    L.tabMediaIndicator({...watch, media_cache:{state:'cached',variant:'unknown'}}),
    L.tabMediaIndicator({...watch, media_cache:{state:'unknown'}}),
    null,
  ]) assert.equal(tooltip(watch, media), title);
  assert.equal(tooltip({face:'yt',state:'live',live:true}, null), title);
  for (const state of ['failed', 'queued', 'missing', 'downloading']) {
    const media = L.tabMediaIndicator({...watch, media_cache:{state,progress_percent:45}});
    const status = state === 'downloading' ? 'Downloading video 45%' : media.description;
    assert.equal(tooltip(watch, media), title + '\n' + status);
    assert.doesNotMatch(tooltip(watch, media), /\n\([^\n]*\)/);
  }
  const audio = L.tabMediaIndicator({...watch, media_cache:{state:'cached',variant:'audio'}});
  assert.equal(tooltip(watch, audio), title + '\n' + audio.description);
  const unknown = L.tabMediaIndicator({...watch, media_cache:{state:'unknown'}});
  assert.equal(tooltip(watch, unknown), title);
  assert.equal(unknown.description, 'Media cache status unavailable');
  const sleeping = {face:'yt',state:'sleeping'};
  assert.equal(tooltip(sleeping, null, true), title + '\nBrowser view unloaded; page state cached');
  assert.equal(tooltip({face:'yt',state:'restoring'}, null), title + '\nWaking');
});
