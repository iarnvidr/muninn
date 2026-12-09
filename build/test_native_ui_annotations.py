"""Exercise native UI failure annotations without launching the native app."""
import ast
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import Mock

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
    'search-fixture': 'Native UI search fixture phase failed.',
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
        self.assertCountEqual(literals, MESSAGES.keys())
        [restore] = [value for value in values if not isinstance(value, ast.Constant)]
        self.assertEqual(ast.unparse(restore), 'previous_milestone')

    def test_post_cookie_phases_start_at_the_intended_boundaries(self):
        main = next(node for node in self.tree.body if isinstance(node, ast.Try))
        boundaries = {
            'feed-graph': 'click(\'#sidebar [data-page="library"]\')',
            'feed-controls': 'click(\'#sidebar [data-page="feeds"]\')',
            'settings': 'click(\'#sidebar [data-page="library"]\')',
            'tab-keyboard': 'tabs = []',
            'search-install': "fixture = pathlib.Path(__file__).with_name('native-search-interactions.js').read_text()",
            'search-fixture': (
                "search = send({'op': 'eval', 'target': 'chrome', 'js': 'return await "
                "window.__muninnNativeSearchInteractions(' + json.dumps(tabs) + ');'}, timeout=60)"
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
            if phase == 'search-fixture':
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
                self.assert_exit(phase.encode(), (17, 0, 0), 17, message)

    def test_bad_marker_uses_fixed_fallback(self):
        for marker in (None, b'', b'chrome', b'feed-grap', b'FEED-GRAPH', b'feed-graph ',
                       b'feed-graph\n', b'feed-graph\xff', b'feed-graph\0', b'feed-graph\0private',
                       b'feed-graph\n::error::private', b'feed-graph' + b'x' * 64,
                       b'SEARCH-INSTALL', b'search-install-extra'):
            with self.subTest(marker=marker):
                self.assert_exit(marker, (17, 0, 0), 17, FALLBACK)

    def test_exit_precedence_and_success(self):
        for statuses, code, message in (
            ((17, 18, 19), 17, MESSAGES['feed-graph']),
            ((0, 18, 19), 18, 'System Events key attempt failed.'),
            ((0, 0, 19), 19, 'Wrapper screenshot capture failed.'),
            ((0, 0, 0), 0, None),
        ):
            with self.subTest(statuses=statuses):
                self.assert_exit(b'feed-graph', statuses, code, message)

    def test_annotation_write_failure_does_not_change_exit_or_skip_cleanup(self):
        self.assert_exit(b'feed-graph', (17, 18, 19), 17, None, stdout='closed')


if __name__ == '__main__':
    unittest.main()
