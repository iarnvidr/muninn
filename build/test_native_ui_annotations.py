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
    'search-deadline-fixture-settled': 'Native UI search reply deadline expired; fixture settlement was observed.',
    'search-deadline-fixture-restore': 'Native UI search reply deadline expired; a layout restore attempt was observed, but fixture settlement was not observed.',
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


class DriverMilestones(unittest.TestCase):
    def setUp(self):
        self.tree = ast.parse((BUILD / 'native-ui-driver.py').read_text())

    def test_driver_sets_only_allowlisted_phases_or_restores_previous_phase(self):
        values = [node.value for node in ast.walk(self.tree) if isinstance(node, ast.Assign)
                  and any(isinstance(t, ast.Name) and t.id == 'milestone' for t in node.targets)]
        literals = [value.value for value in values if isinstance(value, ast.Constant)]
        scope = self.search_scope()
        groups = scope['SEARCH_ASSERTION_MILESTONES']
        self.assertCountEqual(literals + list(groups.values()) + [scope['classify_search_reply'](None)[0]], MESSAGES)
        fixture = (BUILD / 'native-search-interactions.js').read_text()
        self.assertEqual(set(re.findall(r"\bgroup='([a-z-]+)'", fixture)), groups.keys())
        [restore] = [value for value in values if not isinstance(value, ast.Constant)]
        self.assertEqual(ast.unparse(restore), 'previous_milestone')

    def test_search_file_results_use_fixed_failure_milestones(self):
        functions = [node for node in self.tree.body if isinstance(node, ast.FunctionDef)
                     and node.name in ('send', 'search_checkpoint_seen')]
        code = compile(ast.Module(body=functions, type_ignores=[]), 'native-ui-driver.py', 'exec')
        for reply, checkpoint, phase, error in (
                (b'not-json', None, 'search-reply-decode', json.JSONDecodeError),
                (b'[]', None, 'search-reply-decode', RecursionError),
                (None, None, 'search-deadline-command-present', TimeoutError),
                (None, 'invalid', 'search-deadline-command-absent', TimeoutError),
                (None, 'entered', 'search-deadline-fixture-entered', TimeoutError),
                (None, 'restore', 'search-deadline-fixture-restore', TimeoutError),
                (None, 'keyboard', 'search-deadline-fixture-keyboard', TimeoutError),
                (None, 'horizontal', 'search-deadline-fixture-horizontal', TimeoutError),
                (None, 'vertical', 'search-deadline-fixture-vertical', TimeoutError),
                (None, 'settled', 'search-deadline-fixture-settled', TimeoutError)):
            with self.subTest(phase=phase), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                result = root / 'native0002.res.json'
                if reply is not None:
                    result.write_bytes(reply)
                clock = Mock()
                def finish_poll(_):
                    (root / 'native0002.cmd.json').unlink()
                    phases = ('entered', 'vertical', 'horizontal', 'keyboard', 'restore', 'settled')
                    if checkpoint == 'invalid':
                        other = root / 'native0001-search-settled.res.json'
                        other.touch()
                        (root / 'native0002-search-restore.res.json').symlink_to(other)
                        (root / 'native0002-search-keyboard.res.json').write_bytes(b'not empty')
                    else:
                        for observed in phases[:phases.index(checkpoint) + 1]:
                            (root / f'native0002-search-{observed}.res.json').touch()
                    result.write_text('{"passed": true}')  # Too late to pass.
                clock.sleep.side_effect = finish_poll
                clock.monotonic.side_effect = [0, 0, 60] if checkpoint else [0, 0 if reply else 60]
                scope = {'D': root, 'seq': 1, 'milestone': 'search-reply', 'json': json,
                         'stat': stat, 'time': clock}
                exec(code, scope)
                # Different Python builds can reject deep nesting differently.
                # Test the driver's handling of the decoder exception directly.
                loads = Mock(side_effect=RecursionError('decoder recursion limit')) if error is RecursionError else json.loads
                with patch.object(json, 'loads', loads), self.assertRaises(error):
                    scope['send']({'op': 'eval', 'js': 'return searchCheckpointId;'}, timeout=60)
                self.assertEqual(scope['milestone'], phase)
                self.assertEqual(scope['seq'], 2)
                if checkpoint:
                    clock.sleep.assert_called_once_with(.1)
                    self.assertTrue(result.is_file())
                else:
                    clock.sleep.assert_not_called()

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
  const M = {api, searchState: state, settings, applyAppearance() {},
    async setTabLayout(layout) {
      layouts.push(layout);
      if (mode === 'runtime' && layout === 'vertical') throw Error(detail.slice(7));
      if (mode === 'undefined' && layout === 'vertical') throw undefined;
      if (mode === 'cleanup' && layout === 'horizontal') throw Error('cleanup failed');
    }};
  const rect = {getBoundingClientRect: () => ({})};
  const document = {querySelector: selector => selector === '#app' ? {dataset: {tabsLayout: 'horizontal'}} : rect,
    querySelectorAll: () => []};
  const markers = [];
  const window = {Muninn: M, __TAURI_INTERNALS__: {invoke: (command, payload) => {
    assert.equal(command, 'e2e_result');
    markers.push(payload);
    if (mode === 'runtime') return Promise.reject(Error('checkpoint write failed'));
    return new Promise(() => {}); // The fixture must not await checkpoints.
  }}};
  new Function('window', 'document', 'setTimeout', fs.readFileSync(process.argv[1], 'utf8'))(
    window, document, resolve => resolve());
  let reply;
  try { reply = await window.__muninnNativeSearchInteractions([], "native0042"); }
  catch (error) { reply = {error: String(error)}; } // Debug eval bridge behavior.
  assert.deepEqual(markers, [
    {id: 'native0042-search-entered', value: ''},
    ...(['runtime', 'undefined'].includes(mode) ? [] : [{id: 'native0042-search-vertical', value: ''}]),
    {id: 'native0042-search-restore', value: ''},
    {id: 'native0042-search-settled', value: ''},
  ]);
  assert.deepEqual(layouts, ['vertical', 'horizontal']);
  assert.equal(M.api, api);
  assert.equal(M.searchState, state);
  assert.deepEqual(M.settings, settings);
  return reply;
}
(async () => {
  assert.deepEqual(await evalReply('check'), {searchAssertion: 'layout-keyboard', error: detail});
  assert.deepEqual(await evalReply('runtime'), {error: detail});
  assert.deepEqual(await evalReply('undefined'), {error: 'undefined'});
  assert.deepEqual(await evalReply('cleanup'), {error: 'Error: cleanup failed'});
  console.log('fixture tests completed');
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        result = subprocess.run(['node', '-e', script, str(BUILD / 'native-search-interactions.js')],
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), 'fixture tests completed')

    def test_search_fixture_emits_timer_lag_once_at_threshold(self):
        script = r"""
const assert = require('node:assert/strict');
const fs = require('node:fs');
const source = fs.readFileSync(process.argv[1], 'utf8');
const cut = 'M.openSearch();observeTimerLag();await settle();';
assert.ok(source.includes(cut));
// Replay the first cut after another settle, without mocking the entire search page.
const fixture = new Function('window', 'document', 'setTimeout', 'performance', 'KeyboardEvent',
  source.replace(cut, cut + 'observeTimerLag();'));

async function run(excess, reject) {
  const state = {}, tabs = [1, 2], writes = [];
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
  const setTimeout = (resolve, ms) => queueMicrotask(() => {
    now += ms + (extraWaits.shift() ?? 0);
    resolve();
  });
  fixture(window, document, setTimeout, {now: () => now},
    function KeyboardEvent(_, props) { Object.assign(this, props); });
  const reply = await window.__muninnNativeSearchInteractions(tabs, 'native0042');
  assert.deepEqual(reply, {
    searchAssertion: 'local-navigation', error: 'Error: legacy all-types state becomes Videos: undefined',
  });
  assert.equal(M.searchState, state);
  assert.equal(M.settings.tab_layout, 'vertical');
  assert.deepEqual(writes, [
    'entered', 'vertical', 'horizontal', 'keyboard',
    ...(excess === 5000 ? ['timer-lag'] : []), 'restore', 'settled',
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
                if phase.startswith('search-deadline-fixture-'):
                    self.assert_exit(phase.encode(), (17, 0, 0), 17, message + ' Settle-timer lag is unknown.')
                    self.assert_exit(('lag:' + phase).encode(), (17, 0, 0), 17,
                                     message + ' Substantial cumulative settle-timer lag was observed.')
                else:
                    self.assert_exit(phase.encode(), (17, 0, 0), 17, message)

    def test_timer_lag_prefix_requires_exact_fixture_deadline_marker(self):
        for marker in (b'lag:search-reply-io', b'lag:search-deadline-fixture-other',
                       b'lag:search-deadline-fixture-horizontal\0private'):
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
