"""Exercise native UI failure annotations without launching the native app."""
import ast
import json
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

BUILD = Path(__file__).resolve().parent
MESSAGES = {
    'cookie-write': 'First cookie fixture bridge request could not be written.',
    'cookie-reply': 'First cookie fixture bridge reply handling failed.',
    'cookie-fixture': 'First cookie fixture assertion failed.',
    'feed-graph': 'Native UI feed graph fixture phase failed.',
    'feed-controls': 'Native UI feed controls phase failed.',
    'settings': 'Native UI Settings, sidebar or appearance phase failed.',
    'tab-keyboard': 'Native UI tab setup or keyboard checks failed.',
    'search-install': 'Native UI search fixture installation failed.',
    'search-publish': 'Native UI search command could not be published.',
    'search-deadline-command-present': 'Native UI search reply deadline expired; command file was still present.',
    'search-deadline-command-absent': 'Native UI search reply deadline expired; command file was absent.',
    'search-deadline-command-unknown': 'Native UI search reply deadline expired; command file status could not be checked.',
    'search-deadline-fixture-entered': 'Native UI search reply deadline expired; fixture entry was observed, but settlement was not observed.',
    'search-deadline-fixture-settings': 'Native UI search reply deadline expired; the first Settings transition returned.',
    'search-deadline-fixture-legacy-open': 'Native UI search reply deadline expired; legacy Search returned from opening.',
    'search-deadline-fixture-legacy-ready': 'Native UI search reply deadline expired; the legacy Search wait and normalization check completed.',
    'search-deadline-fixture-fresh-open': 'Native UI search reply deadline expired; fresh Search returned from opening.',
    'search-deadline-fixture-local': 'Native UI search reply deadline expired; fresh Search startup checks completed.',
    'search-deadline-fixture-online': 'Native UI search reply deadline expired; local checks completed and the online phase was entered.',
    'search-deadline-fixture-narrow': 'Native UI search reply deadline expired; online navigation checks completed and the narrow-layout phase was entered.',
    'search-deadline-fixture-stale': 'Native UI search reply deadline expired; narrow-layout checks completed and the stale-response phase was entered.',
    'search-deadline-fixture-stale-slow-submit': 'Native UI search reply deadline expired; the first stale-response form submission call returned.',
    'search-deadline-fixture-stale-fast-submit': 'Native UI search reply deadline expired; the replacement form submission call returned.',
    'search-deadline-fixture-stale-fast-release': 'Native UI search reply deadline expired; the first deferred-response release loop completed.',
    'search-deadline-fixture-stale-live-submit': 'Native UI search reply deadline expired; the category-switch form submission call returned.',
    'search-deadline-fixture-stale-live-release': 'Native UI search reply deadline expired; the second deferred-response release loop completed.',
    'search-deadline-fixture-stale-live-checked': 'Native UI search reply deadline expired; the background-category cache and focus checks completed.',
    'search-deadline-fixture-offline': 'Native UI search reply deadline expired; stale-response and cache checks completed and the offline phase was entered.',
    'search-deadline-fixture-tabs': 'Native UI search reply deadline expired; offline checks completed and the tab-result phase was entered.',
    'search-deadline-fixture-reopen': 'Native UI search reply deadline expired; tab-result checks completed and the Search reopen phase was entered.',
    'search-deadline-fixture-reopen-settings': 'Native UI search reply deadline expired; the Settings hook returned during the Search reopen phase.',
    'search-deadline-fixture-reopen-focus': 'Native UI search reply deadline expired; the Search address-focus hook returned.',
    'search-deadline-fixture-reopen-settled': 'Native UI search reply deadline expired; the Search reopen settle wait returned.',
    'search-deadline-fixture-submitted': 'Native UI search reply deadline expired; the final form submission call returned.',
    'search-deadline-fixture-complete': 'Native UI search reply deadline expired; successful Search body completion was observed.',
    'search-deadline-fixture-cleanup': 'Native UI search reply deadline expired; fixture cleanup entry was observed.',
    'search-deadline-fixture-restore': 'Native UI search reply deadline expired; a layout restore attempt was observed, but fixture settlement was not observed.',
    'search-deadline-fixture-restored': 'Native UI search reply deadline expired; the persisted layout restore setter completed.',
    'search-deadline-fixture-settled': 'Native UI search reply deadline expired; fixture settlement was observed (success or failure).',
    'search-deadline-fixture-keyboard': 'Native UI search reply deadline expired; completion of the tab-layout and tab-keyboard checks was observed, but fixture settlement was not observed.',
    'search-deadline-fixture-horizontal': 'Native UI search reply deadline expired; horizontal layout setter completion was observed, but fixture settlement was not observed.',
    'search-deadline-fixture-vertical': 'Native UI search reply deadline expired; vertical layout setter completion was observed, but fixture settlement was not observed.',
    'search-reply-io': 'Native UI search reply file could not be checked, read or removed.',
    'search-reply-decode': 'Native UI search reply file could not be decoded.',
    'search-reply': 'Native UI search fixture did not yield a decoded reply.',
    'search-fixture': 'Native UI search fixture returned an error or failed reply validation.',
    'search-layout-keyboard': 'Native UI search fixture layout or keyboard assertion failed.',
    'search-local-navigation': 'Native UI search fixture local navigation assertion failed.',
    'search-online-navigation': 'Native UI search fixture online navigation assertion failed.',
    'search-stale-cache': 'Native UI search fixture stale response or cache assertion failed.',
    'search-offline': 'Native UI search fixture offline assertion failed.',
    'search-tabs': 'Native UI search fixture tabs assertion failed.',
    'player-fixture': 'Native UI player fixture phase failed.',
    'driver-capture': 'Native UI driver screenshot capture failed.',
}
FALLBACK = 'Native UI driver failed without a recognized milestone.'

BODY_PHASES = (
    'entered', 'vertical', 'horizontal', 'keyboard', 'settings', 'legacy-open',
    'legacy-ready', 'fresh-open', 'local', 'online', 'narrow', 'stale',
    'stale-slow-submit', 'stale-fast-submit', 'stale-fast-release',
    'stale-live-submit', 'stale-live-release', 'stale-live-checked',
    'offline', 'tabs', 'reopen', 'reopen-settings', 'reopen-focus',
    'reopen-settled', 'submitted', 'complete',
)
CLEANUP_PHASES = ('cleanup', 'restore', 'restored', 'settled')
PHASES = BODY_PHASES + CLEANUP_PHASES
FIXTURE_DEADLINE = 'search-deadline-fixture-'
COMMAND_DEADLINE = 'search-deadline-command-'
BODY = ' Successful Search body completion was also observed.'
RESTORED = ' The persisted layout restore setter also completed.'
LAG = ' Substantial cumulative settle-timer lag was observed.'
UNKNOWN_LAG = ' Settle-timer lag is unknown.'
LATE_REPLY = ' A regular reply file was observed after polling ended; it was not read or accepted.'


class DriverMilestones(unittest.TestCase):
    def setUp(self):
        self.tree = ast.parse((BUILD / 'native-ui-driver.py').read_text())

    def test_driver_sets_only_allowlisted_phases_or_restores_previous_phase(self):
        values = [node.value for node in ast.walk(self.tree) if isinstance(node, ast.Assign)
                  and any(isinstance(t, ast.Name) and t.id == 'milestone' for t in node.targets)]
        literals = [value.value for value in values if isinstance(value, ast.Constant)]
        scope = self.search_scope()
        groups = scope['SEARCH_ASSERTION_MILESTONES']
        [deadline] = [node for node in self.tree.body if isinstance(node, ast.FunctionDef)
                      and node.name == 'search_deadline_observation']
        command_stages = [node.value for node in ast.walk(deadline) if isinstance(node, ast.Constant)
                          and isinstance(node.value, str) and node.value.startswith(COMMAND_DEADLINE)]
        protocol = self.protocol_scope()
        phases = protocol['SEARCH_BODY_CHECKPOINTS'] + protocol['SEARCH_CLEANUP_CHECKPOINTS']
        self.assertEqual(phases, PHASES)
        self.assertCountEqual(literals + list(groups.values()) + [scope['classify_search_reply'](None)[0]]
                              + command_stages + [FIXTURE_DEADLINE + phase for phase in phases], MESSAGES)
        fixture = (BUILD / 'native-search-interactions.js').read_text()
        self.assertEqual(set(re.findall(r"\bgroup='([a-z-]+)'", fixture)), groups.keys())
        [restore] = [value for value in values if not isinstance(value, ast.Constant)]
        self.assertEqual(ast.unparse(restore), 'previous_milestone')

    def protocol_scope(self, **context):
        definitions = [node for node in self.tree.body
                       if (isinstance(node, ast.FunctionDef)
                           and node.name in ('send', 'search_checkpoint_seen', 'search_deadline_observation'))
                       or (isinstance(node, ast.Assign) and ast.unparse(node.targets[0]) in (
                           'SEARCH_BODY_CHECKPOINTS', 'SEARCH_CLEANUP_CHECKPOINTS', 'search_deadline_prefix'))]
        scope = {'seq': 1, 'milestone': 'search-reply', 'json': json, 'stat': stat, **context}
        exec(compile(ast.Module(body=definitions, type_ignores=[]), 'native-ui-driver.py', 'exec'), scope)
        return scope

    def test_search_file_results_use_fixed_failure_milestones(self):
        for reply, error in ((b'not-json', json.JSONDecodeError), (b'[]', RecursionError)):
            with self.subTest(error=error), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                result = root / 'native0002.res.json'
                result.write_bytes(reply)
                clock = Mock()
                clock.monotonic.side_effect = [0, 0]
                scope = self.protocol_scope(D=root, time=clock)
                # Decoder recursion limits differ across Python builds.
                loads = Mock(side_effect=RecursionError('decoder recursion limit')) if error is RecursionError else json.loads
                with patch.object(json, 'loads', loads), self.assertRaises(error):
                    scope['send']({'op': 'eval', 'js': 'return searchCheckpointId;'}, timeout=60)
                self.assertEqual(scope['milestone'], 'search-reply-decode')
                self.assertEqual(scope['seq'], 2)
                self.assertEqual(scope['search_deadline_prefix'], '')
                self.assertFalse(result.exists())
                clock.sleep.assert_not_called()

    def test_in_time_reply_does_not_depend_on_diagnostics(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            result = root / 'native0002.res.json'
            clock = Mock()
            clock.monotonic.side_effect = [0, 0, 59.9]

            def publish_reply(_):
                (root / 'native0002.cmd.json').unlink()
                result.write_text('{"passed": true}')

            clock.sleep.side_effect = publish_reply
            scope = self.protocol_scope(D=root, time=clock)
            scope['search_deadline_observation'] = Mock(side_effect=AssertionError('unexpected deadline sample'))
            reply = scope['send']({'op': 'eval', 'js': 'return searchCheckpointId;'}, timeout=60)
            self.assertEqual(reply, {'passed': True})
            self.assertEqual(scope['milestone'], 'search-reply')
            self.assertFalse(result.exists())
            clock.sleep.assert_called_once_with(.1)

    def test_deadline_uses_highest_command_scoped_phase_and_rejects_late_reply(self):
        for phase in PHASES:
            with self.subTest(phase=phase), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                result = root / 'native0002.res.json'
                clock = Mock()

                def finish_poll(_):
                    (root / 'native0002.cmd.json').unlink()
                    for observed in PHASES[:PHASES.index(phase) + 1]:
                        (root / f'native0002-search-{observed}.res.json').touch()
                    (root / 'native0002-search-timer-lag.res.json').touch()
                    result.write_text('{"passed": true}')  # Too late to pass.

                clock.sleep.side_effect = finish_poll
                clock.monotonic.side_effect = [0, 0, 60]
                scope = self.protocol_scope(D=root, time=clock)
                with patch.object(Path, 'read_text', side_effect=AssertionError('late reply read')), self.assertRaises(TimeoutError):
                    scope['send']({'op': 'eval', 'js': 'return searchCheckpointId;'}, timeout=60)
                self.assertEqual(scope['milestone'], FIXTURE_DEADLINE + phase)
                self.assertEqual(scope['search_deadline_prefix'],
                                 'reply:' + ('body:' if phase in CLEANUP_PHASES else '')
                                 + ('restored:' if phase == 'settled' else '') + 'lag:')
                self.assertEqual(scope['seq'], 2)
                clock.sleep.assert_called_once_with(.1)
                self.assertEqual(result.read_text(), '{"passed": true}')

    def test_deadline_observations_do_not_imply_other_phases(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cid = 'native0002'
            final = root / f'{cid}.cmd.json'
            result = root / f'{cid}.res.json'
            scope = self.protocol_scope(D=root)
            observe = scope['search_deadline_observation']
            other = root / 'native0001-search-settled.res.json'
            other.touch()
            (root / f'{cid}-search-restored.res.json').symlink_to(other)
            (root / f'{cid}-search-restore.res.json').mkdir()
            (root / f'{cid}-search-complete.res.json').write_bytes(b'not empty')
            (root / f'{cid}-search-timer-lag.res.json').symlink_to(other)
            result.symlink_to(other)
            final.touch()
            self.assertEqual(observe(cid, final, result), ('', COMMAND_DEADLINE + 'present'))
            final.unlink()
            self.assertEqual(observe(cid, final, result), ('', COMMAND_DEADLINE + 'absent'))
            (root / f'{cid}-search-cleanup.res.json').touch()
            self.assertEqual(observe(cid, final, result), ('', FIXTURE_DEADLINE + 'cleanup'))
            (root / f'{cid}-search-settled.res.json').touch()
            self.assertEqual(observe(cid, final, result), ('', FIXTURE_DEADLINE + 'settled'))
            result.unlink()
            result.mkdir()
            self.assertEqual(observe(cid, final, result), ('', FIXTURE_DEADLINE + 'settled'))
            result.rmdir()
            result.touch()  # A regular file is an observation, not decoded success.
            self.assertEqual(observe(cid, final, result), ('reply:', FIXTURE_DEADLINE + 'settled'))
            (root / f'{cid}-search-restored.res.json').unlink()
            (root / f'{cid}-search-restored.res.json').touch()
            self.assertEqual(observe(cid, final, result), ('reply:restored:', FIXTURE_DEADLINE + 'settled'))
            with patch.object(Path, 'lstat', side_effect=PermissionError):
                self.assertEqual(observe(cid, final, result), ('', COMMAND_DEADLINE + 'unknown'))

    def test_fixture_has_fixed_markers_at_the_intended_boundaries(self):
        fixture = (BUILD / 'native-search-interactions.js').read_text()
        interior = PHASES[3:-1]
        self.assertEqual(re.findall(r"checkpoint\('([a-z-]+)'\)", fixture),
                         ['timer-lag', *interior, 'entered', 'settled'])
        self.assertIn("for(const layout of ['vertical','horizontal'])", fixture)
        self.assertIn('await M.setTabLayout(layout);\n        checkpoint(layout);', fixture)
        self.assertIn("window.muninnOpenSettings();checkpoint('settings');", fixture)
        markers = [*BODY_PHASES[BODY_PHASES.index('stale') : BODY_PHASES.index('offline')],
                   *BODY_PHASES[BODY_PHASES.index('reopen') : BODY_PHASES.index('submitted')]]
        offsets = [fixture.index(f"checkpoint('{phase}')") for phase in markers]
        self.assertEqual(offsets, sorted(offsets))
        for phase in ('legacy-open', 'fresh-open'):
            self.assertIn(f"M.openSearch();checkpoint('{phase}');await settle();", fixture)
        self.assertIn("check('legacy all-types state becomes Videos',M.searchState.onlineType==='videos');\n"
                      "      checkpoint('legacy-ready');", fixture)
        self.assertIn("requestSubmit();checkpoint('submitted');await settle();", fixture)
        self.assertRegex(fixture, r"check\('reopened Search renders online results for capture'.*\n"
                         r"      checkpoint\('complete'\);\n      return \{passed:true,results\};")
        self.assertIn("await M.setTabLayout(original.settings.tab_layout||'horizontal');\n"
                      "        checkpoint('restored');", fixture)
        self.assertIn("finally { checkpoint('settled'); }", fixture)

    def test_post_cookie_phases_start_at_the_intended_boundaries(self):
        main = next(node for node in self.tree.body if isinstance(node, ast.Try))
        boundaries = {
            'feed-graph': 'click(\'#sidebar [data-page="library"]\')',
            'feed-controls': 'click(\'#sidebar [data-page="feeds"]\')',
            'settings': 'click(\'#sidebar [data-page="library"]\')',
            'tab-keyboard': 'tabs = []',
            'search-install': "fixture = pathlib.Path(__file__).with_name('native-search-interactions.js').read_text()",
            'search-reply': (
                "search = send({'op': 'eval', 'target': 'chrome', 'js': 'return await "
                "window.__muninnNativeSearchInteractions(' + json.dumps(tabs) + ', searchCheckpointId);'}, timeout=60)"
            ),
            'player-fixture': "media = os.environ.get('NATIVE_SMOKE_MEDIA_FILE')",
        }
        seen = []
        for index, node in enumerate(main.body[1:-1], 1):
            if not isinstance(node, ast.Assign) or ast.unparse(node.targets[0]) != 'milestone':
                continue
            phase = ast.literal_eval(node.value)
            if phase in boundaries:
                self.assertEqual(ast.unparse(main.body[index + 1]), boundaries[phase])
                seen.append(phase)
            if phase == 'feed-graph':
                self.assertIn("session.get('ok') is True", ast.unparse(main.body[index - 1]))
            if phase == 'search-reply':
                self.assertEqual([ast.unparse(stmt) for stmt in main.body[index - 2:index]], [
                    "install = ev('(()=>{' + fixture + ';return typeof window.__muninnNativeSearchInteractions})()')",
                    "check('search fixture installed', install == 'function', install)",
                ])
            if phase == 'player-fixture':
                self.assertEqual([ast.unparse(stmt) for stmt in main.body[index - 2:index]], [
                    "check('search fixture complete', search.get('passed') is True, search)",
                    "screenshot('search')",
                ])
        self.assertEqual(seen, list(boundaries))

    def search_scope(self):
        definitions = [node for node in self.tree.body
                       if (isinstance(node, ast.FunctionDef) and node.name in ('classify_search_reply', 'check'))
                       or (isinstance(node, ast.Assign) and ast.unparse(node.targets[0]) == 'SEARCH_ASSERTION_MILESTONES')]
        scope = {'json': json, 'tabs': [1, 2], 'report': {'results': []}, 'print': Mock(), 'screenshot': Mock()}
        exec(compile(ast.Module(body=definitions, type_ignores=[]), 'native-ui-driver.py', 'exec'), scope)
        return scope

    def test_search_reply_classification_preserves_validation(self):
        body = next(node.body for node in self.tree.body if isinstance(node, ast.Try))
        start = next(i for i, stmt in enumerate(body) if ast.unparse(stmt) == "milestone = 'search-reply'")
        end = next(i for i, stmt in enumerate(body) if ast.unparse(stmt) == "screenshot('search')")
        code = compile(ast.Module(body=body[start:end + 1], type_ignores=[]), 'native-ui-driver.py', 'exec')
        error = 'Error: private fixture detail\n::error::not an annotation'
        plain = {'error': error}
        failed = {'passed': True, 'results': [{'name': 'failed row', 'passed': False, 'detail': 'original'}]}
        cases = [
            (TimeoutError(), 'search-reply', TimeoutError, None),
            (json.JSONDecodeError('bad reply', '', 0), 'search-reply', ValueError, None),
            (None, 'search-fixture', AttributeError, None),
            (plain, 'search-fixture', AssertionError, plain),
            (failed, 'search-fixture', AssertionError, failed),
            ({'searchAssertion': 'search-offline\n::error::private', **plain}, 'search-fixture', AssertionError, plain),
            ({'searchAssertion': ['offline'], **plain}, 'search-fixture', AssertionError,
             {'searchAssertion': ['offline'], **plain}),
            ({'searchAssertion': 'offline', **failed}, 'search-fixture', AssertionError,
             {'searchAssertion': 'offline', **failed}),
        ] + [({'searchAssertion': group, **plain}, 'search-' + group, AssertionError, plain)
             for group in ('layout-keyboard', 'local-navigation', 'online-navigation', 'stale-cache', 'offline', 'tabs')]
        for reply, milestone, exc, evidence in cases:
            with self.subTest(reply=reply):
                scope = self.search_scope()
                scope['send'] = Mock(side_effect=reply) if isinstance(reply, Exception) else Mock(return_value=reply)
                with self.assertRaises(exc) as raised:
                    exec(code, scope)
                self.assertEqual(scope['milestone'], milestone)
                self.assertEqual(scope['report'].get('search'), evidence)
                if evidence == plain:
                    self.assertEqual(str(raised.exception), f'search fixture complete: {plain!r}')
                scope['screenshot'].assert_not_called()
        scope = self.search_scope()
        scope['send'] = Mock(return_value={'passed': True, 'results': [{'name': 'row', 'passed': True}]})
        exec(code, scope)
        self.assertEqual([row['name'] for row in scope['report']['results']], ['search row', 'search fixture complete'])
        scope['screenshot'].assert_called_once_with('search')

    def test_search_fixture_tags_only_its_own_check_error(self):
        script = r"""
const assert = require('node:assert/strict');
const fs = require('node:fs');
const detail = 'Error: vertical preference applied: {"layout":"horizontal"}';
async function evalReply(mode) {
  const api = () => {}, state = {}, settings = {tab_layout: 'horizontal'};
  const layouts = [];
  let beginRestore, endRestore;
  const restoring = new Promise(resolve => { beginRestore = resolve; });
  const resumeRestore = new Promise(resolve => { endRestore = resolve; });
  const M = {api, searchState: state, settings,
    applyAppearance() { if (mode === 'appearance') throw Error('appearance failed'); },
    async setTabLayout(layout) {
      layouts.push(layout);
      if (mode === 'runtime' && layout === 'vertical') throw Error(detail.slice(7));
      if (mode === 'undefined' && layout === 'vertical') throw undefined;
      if (layout === 'horizontal') {
        assert.equal(M.api, api); // Use the real settings API for restoration.
        assert.equal(M.searchState, state);
        assert.deepEqual(M.settings, settings);
        if (mode === 'cleanup') throw Error('cleanup failed');
        if (mode === 'pending') { beginRestore(); await resumeRestore; }
      }
    }};
  const rect = {getBoundingClientRect: () => ({})};
  const document = {querySelector: selector => selector === '#app' ? {dataset: {tabsLayout: 'horizontal'}} : rect,
    querySelectorAll: () => []};
  const markers = [];
  const window = {Muninn: M, __TAURI_INTERNALS__: {invoke: (command, payload) => {
    assert.equal(command, 'e2e_result');
    markers.push(payload);
    if (mode === 'runtime') return Promise.reject(Error('checkpoint write failed'));
    if (mode === 'sync-ipc') throw Error('checkpoint invocation failed');
    return new Promise(() => {}); // The fixture must not await checkpoints.
  }}};
  new Function('window', 'document', 'setTimeout', fs.readFileSync(process.argv[1], 'utf8'))(
    window, document, resolve => resolve());
  const running = window.__muninnNativeSearchInteractions([], 'native0042')
    .catch(error => ({error: String(error)})); // Debug eval bridge behavior.
  if (mode === 'pending') {
    await Promise.race([restoring, running.then(() => assert.fail('restore was not awaited'))]);
    assert.deepEqual(markers.slice(-2).map(marker => marker.id),
      ['native0042-search-cleanup', 'native0042-search-restore']);
    endRestore();
  }
  const reply = await running;
  assert.deepEqual(markers, [
    {id: 'native0042-search-entered', value: ''},
    ...(['runtime', 'undefined'].includes(mode) ? [] : [{id: 'native0042-search-vertical', value: ''}]),
    {id: 'native0042-search-cleanup', value: ''},
    {id: 'native0042-search-restore', value: ''},
    ...(mode === 'cleanup' ? [] : [{id: 'native0042-search-restored', value: ''}]),
    {id: 'native0042-search-settled', value: ''},
  ]);
  assert.deepEqual(layouts, ['vertical', 'horizontal']);
  assert.equal(M.api, api);
  assert.equal(M.searchState, state);
  assert.deepEqual(M.settings, settings);
  return reply;
}
(async () => {
  for (const mode of ['check', 'pending', 'sync-ipc']) {
    assert.deepEqual(await evalReply(mode), {searchAssertion: 'layout-keyboard', error: detail});
  }
  assert.deepEqual(await evalReply('runtime'), {error: detail});
  assert.deepEqual(await evalReply('undefined'), {error: 'undefined'});
  assert.deepEqual(await evalReply('cleanup'), {error: 'Error: cleanup failed'});
  assert.deepEqual(await evalReply('appearance'), {error: 'Error: appearance failed'});
  console.log('fixture tests completed');
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        result = subprocess.run(['node', '--unhandled-rejections=strict', '-e', script,
                                 str(BUILD / 'native-search-interactions.js')],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), 'fixture tests completed')

    def test_search_fixture_emits_timer_lag_once_at_threshold(self):
        script = r"""
const assert = require('node:assert/strict');
const fs = require('node:fs');
const fixture = new Function('window', 'document', 'setTimeout', 'performance', 'KeyboardEvent',
  fs.readFileSync(process.argv[1], 'utf8'));

async function run(excess, reject) {
  const state = {}, tabs = [1, 2], writes = [];
  let firstSearchWait, notifyWait;
  const waitScheduled = new Promise(resolve => { notifyWait = resolve; });
  const M = {api() {}, searchState: state, settings: {tab_layout: 'vertical'}, tabs: {active: 1},
    async setTabLayout(layout) { M.settings.tab_layout = layout; },
    async activateTab(id) { M.tabs.active = id; },
    openSearch() {}, // Leave legacy state unchanged to trigger the real local-navigation check.
    applyAppearance() {}};
  const rect = {getBoundingClientRect: () => ({left: 0, right: 0, top: 0, bottom: 0, toJSON: () => ({})})};
  const nodes = tabs.map(id => ({...rect, dataset: {id}, querySelector: () => rect}));
  const buttons = nodes.map((parentNode, i) => ({parentNode, focus() {},
    dispatchEvent(event) { if (event.key !== 'Tab') M.tabs.active = tabs[1 - i]; }}));
  const document = {
    querySelector: selector => selector === '#app' ? {dataset: {tabsLayout: M.settings.tab_layout}} : rect,
    querySelectorAll: selector => selector === '#tabstrip .tab' ? nodes : buttons,
  };
  const window = {Muninn: M, muninnOpenSettings() {}, __TAURI_INTERNALS__: {invoke(command, payload) {
    writes.push([command, payload]);
    return reject && payload.id === 'native0042-search-timer-lag'
      ? Promise.reject(Error('checkpoint write failed')) : Promise.resolve();
  }}};
  let now = 0;
  const extraWaits = [2500, excess - 2500]; // Cumulative, not one late timer.
  const setTimeout = (resolve, ms) => {
    const finish = () => { now += ms + (extraWaits.shift() ?? 0); resolve(); };
    if (writes.at(-1)?.[1].id === 'native0042-search-legacy-open') {
      firstSearchWait = finish;
      notifyWait();
    } else queueMicrotask(finish);
  };
  fixture(window, document, setTimeout, {now: () => now},
    function KeyboardEvent(_, props) { Object.assign(this, props); });
  const running = window.__muninnNativeSearchInteractions(tabs, 'native0042');
  await Promise.race([waitScheduled, running.then(() => assert.fail('legacy wait was not awaited'))]);
  assert.deepEqual(writes.slice(-3).map(([, payload]) => payload.id),
    ['keyboard', 'settings', 'legacy-open'].map(phase => 'native0042-search-' + phase));
  firstSearchWait();
  const reply = await running;
  assert.deepEqual(reply, {
    searchAssertion: 'local-navigation', error: 'Error: legacy all-types state becomes Videos: undefined',
  });
  assert.equal(M.searchState, state);
  assert.equal(M.settings.tab_layout, 'vertical');
  assert.deepEqual(writes, [
    'entered', 'vertical', ...(excess === 5000 ? ['timer-lag'] : []),
    'horizontal', 'keyboard', 'settings', 'legacy-open', 'cleanup', 'restore', 'restored', 'settled',
  ].map(phase => ['e2e_result', {id: 'native0042-search-' + phase, value: ''}]));
}
(async () => {
  await run(4999, false);
  await run(5000, false);
  await run(5000, true);
  console.log('fixture tests completed');
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        result = subprocess.run(['node', '--unhandled-rejections=strict', '-e', script,
                                 str(BUILD / 'native-search-interactions.js')],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), 'fixture tests completed')

    def test_search_tail_requires_offline_guard_tab_switch_and_screenshot_results(self):
        script = r"""
const assert = require('node:assert/strict');
const fs = require('node:fs');
const source = fs.readFileSync(process.argv[1], 'utf8');
const start = source.indexOf("      checkpoint('offline');");
const end = source.indexOf('      return {passed:true,results};', start);
assert.ok(start >= 0 && end > start);
// Run the fixture's actual final phases with only the shell/DOM boundaries mocked.
const tail = Object.getPrototypeOf(async () => {}).constructor('ctx', `
  const {M, window, document, tabs, checkpoint, choose, query, settle, check, rows, onlineCalls}=ctx;
  let group;
  ${source.slice(start, end)}
`);
async function run(mode, failure, expected) {
  const phases = [], tabs = [1, 2], onlineCalls = Array(6).fill(null);
  const M = {settings: {offline_mode: false}, page: 'search', tabs: {active: 1, list: tabs}};
  let field = '', disabled = false, reopened = false, polled = false;
  const hit = {dataset: {id: '2'}, click() {
    if (mode !== 'ignored-click') { M.tabs.active = 2; M.page = null; }
  }};
  const form = {requestSubmit() {
    if (!reopened) {
      assert.equal(M.settings.offline_mode, true);
      if (mode === 'offline-fetch') onlineCalls.push({query: field, category: 'videos'});
    } else if (mode !== 'empty-capture') onlineCalls.push({query: field, category: 'videos'});
  }};
  const ctx = {M, tabs, onlineCalls, checkpoint: phase => phases.push(phase),
    choose() { disabled = M.settings.offline_mode; },
    async query(value) {
      field = value;
      if (value === 'offline') {
        // A live settings response during the query wait replaces the object.
        M.settings = {offline_mode: false};
        polled = true;
      }
    },
    async settle() { assert.equal(M.settings.offline_mode, false); },
    check: (name, value) => assert.ok(value, name),
    rows: band => band === 0
      ? (mode === 'empty-capture' ? [] : Array(2).fill({dataset: {searchKind: 'videos'}}))
      : [hit],
    document: {
      activeElement: {id: 'universal-query'},
      querySelector: selector => selector === '#search-youtube' ? {disabled} : form,
    },
    window: {
      muninnOpenSettings() { M.page = 'settings'; },
      muninnFocusAddress() { M.page = 'search'; reopened = true; },
    },
  };
  if (failure) await assert.rejects(tail(ctx), failure);
  else await tail(ctx);
  assert.ok(polled);
  assert.equal(M.settings.offline_mode, false);
  assert.deepEqual(phases, expected);
}
(async () => {
  await run('ok', null, ['offline', 'tabs', 'reopen', 'reopen-settings', 'reopen-focus', 'reopen-settled', 'submitted', 'complete']);
  await run('offline-fetch', /offline Enter does not fetch/, ['offline']);
  await run('ignored-click', /tab result activates existing native tab/, ['offline', 'tabs']);
  await run('empty-capture', /renders online results for capture/, ['offline', 'tabs', 'reopen', 'reopen-settings', 'reopen-focus', 'reopen-settled', 'submitted']);
  console.log('fixture tests completed');
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        result = subprocess.run(['node', '--unhandled-rejections=strict', '-e', script,
                                 str(BUILD / 'native-search-interactions.js')],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), 'fixture tests completed')

    def test_driver_capture_restores_phase_only_on_success(self):
        capture = next(node for node in self.tree.body
                       if isinstance(node, ast.FunctionDef) and node.name == 'screenshot')
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'fixture.png'
            run = Mock(return_value=subprocess.CompletedProcess([], 0, '', ''))
            scope = {'SHOTDIR': path.parent, 'report': {'screenshots': {}},
                     'subprocess': Mock(run=run), 'milestone': 'feed-graph'}
            exec(compile(ast.Module(body=[capture], type_ignores=[]), 'native-ui-driver.py', 'exec'), scope)
            path.touch()
            scope['screenshot']('fixture')
            self.assertEqual(scope['milestone'], 'feed-graph')
            self.assertEqual(scope['report']['screenshots'], {'fixture': str(path)})

            path.unlink()  # A zero exit without an image is still a capture failure.
            with self.assertRaises(RuntimeError):
                scope['screenshot']('fixture')
            self.assertEqual(scope['milestone'], 'driver-capture')


@unittest.skipUnless(shutil.which('bash'), 'bash is unavailable')
class WrapperAnnotations(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        wrapper = (BUILD / 'native-ui-smoke.sh').read_text()
        prefix = wrapper.split('\napp=', 1)[0]
        # Exercise the actual annotation handler, final trap and exit selection,
        # not any of the wrapper's app, fixture or capture commands.
        trap = [line for line in wrapper.splitlines() if line.startswith('trap ')][-1]
        exits = wrapper.split('# Select the annotation using the same precedence as the exit status.\n', 1)[1]
        cls.script = prefix + '''
scratch=$1
interaction_status=$2
key_status=$3
screenshot_status=$4
cleanup() { : > "$scratch/cleaned"; }
shopt -s nocasematch
if [[ "$5" == closed ]]; then exec 1>&-; fi
''' + trap + '\n' + exits

    def assert_exit(self, marker, statuses, code, message, stdout='open'):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            if marker is not None:
                (root / 'driver-stage').write_bytes(marker)
            result = subprocess.run(['bash', '-c', self.script, 'fixture', directory,
                                     *map(str, statuses), stdout], capture_output=True)
            self.assertEqual(result.returncode, code)
            self.assertTrue((root / 'cleaned').is_file(), 'EXIT trap must still clean up')
        self.assertEqual(result.stderr, b'')
        expected = b'' if message is None else f'::error title=Native UI smoke::{message}\n'.encode()
        self.assertEqual(result.stdout, expected)

    def test_exact_messages_for_all_driver_phases(self):
        for phase, message in MESSAGES.items():
            with self.subTest(phase=phase):
                if phase.startswith(FIXTURE_DEADLINE):
                    self.assert_exit(phase.encode(), (17, 0, 0), 17, message + UNKNOWN_LAG)
                    self.assert_exit(('lag:' + phase).encode(), (17, 0, 0), 17, message + LAG)
                    self.assert_exit(('reply:lag:' + phase).encode(), (17, 0, 0), 17, message + LAG + LATE_REPLY)
                else:
                    self.assert_exit(phase.encode(), (17, 0, 0), 17, message)
                    if phase.startswith(COMMAND_DEADLINE):
                        self.assert_exit(('reply:' + phase).encode(), (17, 0, 0), 17, message + LATE_REPLY)

    def test_cleanup_can_report_body_and_reply_independently(self):
        for cleanup in CLEANUP_PHASES:
            phase = FIXTURE_DEADLINE + cleanup
            for prefix, suffix in (('body:', BODY + UNKNOWN_LAG), ('reply:', UNKNOWN_LAG + LATE_REPLY),
                                   ('reply:body:lag:', BODY + LAG + LATE_REPLY)):
                with self.subTest(phase=phase, prefix=prefix):
                    self.assert_exit((prefix + phase).encode(), (17, 0, 0), 17, MESSAGES[phase] + suffix)

    def test_settlement_can_also_report_successful_layout_restore(self):
        phase = FIXTURE_DEADLINE + 'settled'
        self.assert_exit(('restored:' + phase).encode(), (17, 0, 0), 17,
                         MESSAGES[phase] + RESTORED + UNKNOWN_LAG)
        longest = ('reply:body:restored:lag:' + phase).encode()
        self.assert_exit(longest, (17, 0, 0), 17, MESSAGES[phase] + BODY + RESTORED + LAG + LATE_REPLY)
        for suffix in (b'\0', b'x', b'\n::error::private'):
            self.assert_exit(longest + suffix, (17, 0, 0), 17, FALLBACK)

    def test_observation_prefixes_require_exact_deadline_markers(self):
        for marker in (b'lag:search-reply-io', b'reply:search-reply-decode', b'lag:search-deadline-command-present',
                       b'lag:search-deadline-fixture-other', b'lag:search-deadline-fixture-horizontal\0private',
                       b'body:search-deadline-fixture-complete', b'body:search-deadline-command-absent',
                       b'lag:reply:search-deadline-fixture-settled', b'REPLY:search-deadline-fixture-settled',
                       b'restored:search-deadline-fixture-restored', b'restored:search-deadline-command-absent',
                       b'restored:body:search-deadline-fixture-settled',
                       b'reply:reply:search-deadline-fixture-settled',
                       b'reply:body:lag:search-deadline-fixture-restored\0',
                       b'reply:body:lag:search-deadline-fixture-restoredx',
                       b'reply:body:lag:search-deadline-fixture-restored\n::error::private'):
            with self.subTest(marker=marker):
                self.assert_exit(marker, (17, 0, 0), 17, FALLBACK)

    def test_bad_marker_uses_fixed_fallback(self):
        for marker in (None, b'', b'chrome', b'feed-grap', b'FEED-GRAPH', b'feed-graph ',
                       b'feed-graph\n', b'feed-graph\xff', b'feed-graph\0', b'feed-graph\0private',
                       b'feed-graph\n::error::private', b'feed-graph' + b'x' * 64,
                       b'SEARCH-INSTALL', b'search-install-extra', b'search-offline\n::error::private'):
            with self.subTest(marker=marker):
                self.assert_exit(marker, (17, 0, 0), 17, FALLBACK)

    def test_exit_precedence_and_success(self):
        for statuses, code, message in (
            ((17, 18, 19), 17, MESSAGES['search-layout-keyboard']),
            ((0, 18, 19), 18, 'System Events key attempt failed.'),
            ((0, 0, 19), 19, 'Wrapper screenshot capture failed.'),
            ((0, 0, 0), 0, None),
        ):
            with self.subTest(statuses=statuses):
                self.assert_exit(b'search-layout-keyboard', statuses, code, message)

    def test_annotation_write_failure_does_not_change_exit_or_skip_cleanup(self):
        self.assert_exit(b'feed-graph', (17, 18, 19), 17, None, stdout='closed')


if __name__ == '__main__':
    unittest.main()
