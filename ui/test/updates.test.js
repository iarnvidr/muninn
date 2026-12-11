'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const U = require('../updates.js');
test('all updater lifecycle states have safe actionable view', () => {
  for (const state of ['idle','checking','current','available','downloading','retrying','installing','unavailable','failed','ready_to_install','installed']) {
    const v = U.view({ state, available_version: state === 'available' ? '2.0' : undefined });
    assert.equal(v.state, state); assert.ok(v.label); assert.equal(v.canInstall, state === 'ready_to_install');
  }
});
test('missing status and missing first release are not reported current', () => {
  assert.equal(U.view(null).state, 'unavailable');
  assert.equal(U.view({ state: 'available' }).state, 'unavailable');
});
test('progress is bounded and release notes pass through as capped inert text', () => {
  assert.equal(U.normalize({ state: 'downloading', progress: 150 }).progress, 100);
  assert.equal(U.normalize({ state: 'downloading', progress: -2 }).progress, 0);
  const notes = 'First line\nSecond line';
  assert.equal(U.view({ state: 'available', available_version: '2', notes }).notes, notes);
  const hostile = '<img src=x onerror=alert(1)>';
  assert.equal(U.view({ state: 'available', available_version: '2', notes: hostile }).notes, hostile);
  assert.equal(typeof U.view({ state: 'available', available_version: '2', notes: hostile }).notes, 'string');
  assert.equal(U.view({ state: 'available', available_version: '2', notes: 'x'.repeat(20000) }).notes.length, 16384);
  const pages = require('node:fs').readFileSync(require.resolve('../pages.js'), 'utf8');
  assert.match(pages, /updateNotes\.textContent = v\.notes/);
  assert.doesNotMatch(pages, /updateNotes\.innerHTML/);
});
test('stable channel semantics, cumulative progress, cancellation boundaries and actual version', () => {
  const v = U.view({ state: 'downloading', downloaded: 6, content_length: 10, channel: 'stable', meta: { version: '1.2.3' } });
  assert.equal(v.progress, 60); assert.equal(v.downloaded, 6); assert.equal(v.channel, 'stable'); assert.equal(v.installedVersion, '1.2.3');
  assert.equal(v.canCancel, true); assert.equal(U.view({ state: 'checking' }).canCancel, true);
  assert.equal(U.view({ state: 'installing' }).canCancel, false); assert.equal(U.view({ state: 'ready_to_install' }).canInstall, true);
  assert.match(U.view({ state: 'current', channel: 'stable' }).label, /up to date/);
});
test('retry delay is visible and cancellable; a full restart can reset progress', () => {
  const retry = U.view({ state: 'retrying', downloaded: 6, content_length: 10,
    attempt: 1, max_attempts: 4, retry_in_ms: 2000, message: 'The download stalled.' });
  assert.match(retry.label, /Retrying.*in 2 s.*retry 1 of 3.*stalled/);
  assert.equal(retry.progress, 60);
  assert.equal(retry.busy, true);
  assert.equal(retry.canCheck, false);
  assert.equal(retry.canCancel, true);
  assert.equal(retry.canInstall, false);
  assert.equal(U.view({ state: 'downloading', downloaded: 0, content_length: 20 }).progress, 0);
  assert.equal(U.view({ state: 'retrying', downloaded: 0, content_length: null }).progress, null);
});
test('errors and offline unavailable do not expose unspecified fields', () => {
  const v = U.view({ state: 'failed', error: 'offline', token: 'secret' });
  assert.equal(v.label, 'offline'); assert.equal('token' in v, false);
});
test('PR build is a distinct opt-in discovery outcome, never an in-place update', () => {
  const candidate = U.view({ state: 'pr_candidate', pr_number: 43, run_id: 42425419454,
    source_sha: '9f2cfdd79c070888028dac68b89f0335bb3d7f70',
    url: 'https://github.com/iarnvidr/muninn/actions/runs/42425419454' });
  assert.equal(candidate.prNumber, 43);
  assert.equal(candidate.canOpenPrBuild, true);
  assert.equal(candidate.canDownload, false);
  assert.equal(candidate.canInstall, false);
  assert.equal(candidate.sourceSha.slice(0, 7), '9f2cfdd');
  assert.equal(U.view({ ...candidate, url: 'https://example.com/unsafe' }).state, 'unavailable');
});

test('Settings reconciles updater polling, cancellation, and Offline controls', async () => {
  const vm = require('node:vm');
  const fs = require('node:fs');
  const buttons = new Map(), timers = new Map(), statuses = [];
  let nextTimer = 0, checks = 0, cancels = 0, rejectCancel = false, finishCheck;
  function h(tag, props = {}) {
    const el = { ...props, classList: { add() {} }, append() {}, replaceChildren() {},
      addEventListener() {}, removeAttribute(name) { delete this[name]; } };
    if (tag === 'button') buttons.set(props.text, el);
    if (tag === 'progress') buttons.set('progress', el);
    if (props?.id === 'update-channel') buttons.set('channel', el);
    return el;
  }
  const M = {
    h, setText: (el, text) => { el.textContent = text; if (el.role === 'status' && el.class === 'muted') buttons.set('status', el); }, setHidden: (el, value) => { el.hidden = value; },
    L: { SETTINGS_FIELDS: [], developerMode: () => false, settingsPatch: () => ({ patch: {} }) },
    settings: {}, api: async () => ({}),
    pollSystemNow: async () => {}, flashError: assert.fail, errText: e => e.message,
    invoke(command) {
      if (command === 'updater_check') {
        checks++;
        return checks === 1 ? new Promise(resolve => { finishCheck = resolve; }) : Promise.resolve({ state: 'idle' });
      }
      if (command === 'updater_status') return new Promise(resolve => statuses.push(resolve));
      if (command === 'updater_cancel') { cancels++; return rejectCancel ? Promise.reject(new Error('Cancel rejected')) : Promise.resolve(); }
      if (command === 'youtube_session_status') return Promise.resolve(null);
      throw new Error(`unexpected command ${command}`);
    },
  };
  vm.runInNewContext(fs.readFileSync(require.resolve('../pages.js'), 'utf8'), {
    window: { Muninn: M, MuninnUpdates: U, __TAURI_INTERNALS__: { invoke() {} } },
    document: { createTextNode: text => text },
    localStorage: { getItem: () => 'stable' },
    setTimeout(fn, ms) { timers.set(++nextTimer, { fn, ms }); return nextTimer; },
    clearTimeout(id) { timers.delete(id); },
  });
  const settle = () => new Promise(resolve => setImmediate(resolve));
  function tickUpdate() {
    const timer = [...timers].find(([, { ms }]) => ms === 1000);
    assert.ok(timer, 'updater polling should continue');
    timers.delete(timer[0]);
    timer[1].fn();
  }

  const page = M.pages.settings;
  page.mount(h('main'));
  const replyToMount = statuses.shift();
  replyToMount({ state: 'retrying', downloaded: 6, content_length: 10, attempt: 1, max_attempts: 4, retry_in_ms: 2000 });
  await settle();
  assert.equal(buttons.get('progress').value, 60);
  assert.equal(buttons.get('Cancel update').hidden, false);
  tickUpdate();
  const stalePoll = statuses.shift();
  const cancelling = buttons.get('Cancel update').onclick();
  assert.equal(cancels, 1);
  assert.equal(buttons.get('Cancel update').disabled, true);
  await settle();
  statuses.shift()({ state: 'idle' });
  await cancelling;
  stalePoll({ state: 'downloading', downloaded: 8, content_length: 10 });
  await settle();
  assert.equal(buttons.get('Cancel update').hidden, true);
  assert.equal(buttons.get('progress').hidden, true);
  assert.ok(![...timers.values()].some(({ ms }) => ms === 1000));

  page.unmount();
  page.mount(h('main'));
  assert.equal(buttons.get('channel').disabled, true, 'wait for initial native status on remount');
  assert.equal(buttons.get('Check for updates').disabled, true);
  statuses.shift()({ state: 'downloading', downloaded: 0, content_length: 10 });
  await settle();
  assert.equal(buttons.get('progress').value, 0);
  assert.equal(buttons.get('Cancel update').hidden, false);
  rejectCancel = true;
  const rejected = buttons.get('Cancel update').onclick();
  await settle();
  assert.equal(cancels, 2);
  assert.equal(buttons.get('Cancel update').disabled, true, 'wait for native status after rejection');
  statuses.shift()({ state: 'downloading', downloaded: 1, content_length: 10 });
  await rejected;
  for (let i = 0; i < 125; i++) {
    tickUpdate();
    statuses.shift()({ state: 'downloading', downloaded: 2, content_length: 10 });
    await settle();
  }
  tickUpdate();
  statuses.shift()({ state: 'failed', message: 'Download stalled' });
  await settle();
  assert.equal(buttons.get('status').textContent, 'Download stalled');
  assert.ok(![...timers.values()].some(({ ms }) => ms === 1000));

  const channel = buttons.get('channel');
  channel.value = 'preview';
  const channelChange = channel.onchange();
  await settle();
  statuses.shift()({ state: 'failed', error: 'Download stalled' });
  await channelChange;
  assert.equal(channel.value, 'stable');

  const checking = buttons.get('Check for updates').onclick();
  page.unmount();
  page.mount(h('main'));
  statuses.shift()({ state: 'idle' });
  await settle();
  assert.equal(buttons.get('Check for updates').disabled, true);
  finishCheck({ state: 'checking' });
  await settle();
  assert.equal(buttons.get('Check for updates').disabled, true, 'wait for native status after handoff');
  statuses.shift()({ state: 'checking' });
  await checking;
  assert.equal(buttons.get('Cancel update').hidden, false);
  page.unmount();
  page.mount(h('main'));
  statuses.shift()({ state: 'downloading', downloaded: 0, content_length: 10 });
  await settle();
  tickUpdate();
  const pending = statuses.shift();
  page.unmount();
  pending({ state: 'ready_to_install' });
  await settle();
  assert.equal(buttons.get('Install and restart').hidden, true);
  assert.ok(![...timers.values()].some(({ ms }) => ms === 1000));

  M.settings.offline_mode = true;
  M.offline = false; // The local API is still reachable in deliberate Offline mode.
  page.mount(h('main'));
  statuses.shift()({ state: 'ready_to_install', version: '2.0.0' });
  await settle();
  const check = buttons.get('Check for updates'), install = buttons.get('Install and restart');
  assert.equal(check.disabled, true);
  assert.equal(install.hidden, false);
  assert.equal(install.disabled, true);
  assert.equal(buttons.get('channel').disabled, false, 'channel changes remain available Offline');
  assert.match(buttons.get('status').textContent, /Ready to install.*Reconnect/);
  const blockedCheck = check.onclick(); // Direct calls must also be guarded.
  assert.equal(checks, 1, 'no additional Check IPC while Offline');
  await blockedCheck;
  await install.onclick(); // Would call the (absent) confirmation function if not guarded.
  M.settings.offline_mode = false;
  page.refreshUpdateControls(); // Same status, no native IPC or remount needed.
  assert.equal(check.disabled, false);
  assert.equal(install.disabled, false);
  assert.match(buttons.get('status').textContent, /Ready to install/);
  assert.doesNotMatch(buttons.get('status').textContent, /Reconnect/);
  assert.equal(statuses.length, 0, 'reconnect does not replace the ready status');
  M.offline = true;
  page.refreshUpdateControls();
  assert.equal(check.disabled, true, 'the local service being unreachable also blocks checks');
  assert.equal(install.disabled, true);
  page.unmount();
});
