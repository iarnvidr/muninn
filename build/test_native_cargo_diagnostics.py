"""Exercise the builder's Cargo boundary with stubs, without a Mac or Rust toolchain."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

BUILDER = Path(__file__).with_name('build-native-macos.sh')
PHASE = '::error::Native packaging phase failed: '


class NativeCargoDiagnostics(unittest.TestCase):
    def test_workspace_status_and_fixed_annotations(self):
        compile_error = 'error: could not compile `private` due to 1 previous error\n'
        test_error = 'error: test failed, to rerun pass `--test private`\n'
        for stderr, status, subphase, broken_tee in (
                (compile_error, 101, 'compile-or-build', False),
                (test_error, 101, 'test-run', False),
                (compile_error + test_error, 101, 'unknown', False),
                ('error: unexpected detail\n', 101, 'unknown', False),
                (test_error, 37, 'unknown', True),
                ('', 0, None, False)):
            with self.subTest(subphase=subphase, status=status, broken_tee=broken_tee), tempfile.TemporaryDirectory() as d:
                root = Path(d)
                scratch = root / 'scratch'
                scratch.mkdir()
                scripts = {
                    'uname': 'case "$1" in -s) echo Darwin;; -m) echo arm64;; *) exit 99;; esac',
                    'cargo': '''[ "$*" = 'test --locked --workspace' ] || exit 99
printf 'cargo\\n' >> "$FIXTURE/calls"
printf 'stdout\\n'
printf '%s' "$CARGO_STDERR" >&2
exit "$CARGO_STATUS"''',
                    'node': 'printf "node\\n" >> "$FIXTURE/calls"; exit 29',
                }
                if broken_tee:
                    scripts['tee'] = 'echo private >&2; exit 74'
                for name, script in scripts.items():
                    path = root / name
                    path.write_text(f'#!/bin/sh\n{script}\n')
                    path.chmod(0o700)
                env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}', TMPDIR=str(scratch),
                           FIXTURE=d, GITHUB_ACTIONS='true', CARGO_STATUS=str(status), CARGO_STDERR=stderr)
                result = subprocess.run(['bash', str(BUILDER), str(root / 'out')], env=env,
                                        capture_output=True, timeout=10)
                annotation = (f'cargo_workspace_tests (exit {status}); Cargo-test subphase: {subphase}'
                              if status else 'node_tests (exit 29)')
                self.assertEqual(result.returncode, status or 29)
                self.assertEqual(result.stdout, f'stdout\n{PHASE}{annotation}\n'.encode())
                self.assertEqual(result.stderr, stderr.encode())
                self.assertEqual((root / 'calls').read_text(), 'cargo\n' if status else 'cargo\nnode\n')
                self.assertEqual(list(scratch.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
