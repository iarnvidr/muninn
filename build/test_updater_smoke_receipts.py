#!/usr/bin/env python3
"""Deterministic receipt lifecycle regressions without launching a native app."""
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
WRAPPER = (ROOT / 'build/updater-smoke/run-macos.sh').read_text()
HANDLER = WRAPPER.split('\ntrap cleanup EXIT\n', 1)[0] + '\ntrap cleanup EXIT\n'
NAMES = ('healthy-result.json', 'tampered-result.json', 'evidence.json')


@unittest.skipUnless(shutil.which('bash') and sys.platform in ('darwin', 'linux'),
                     'requires bash and a platform with an exclusive rename')
class ReceiptLifecycle(unittest.TestCase):
    def setUp(self):
        fixture = tempfile.TemporaryDirectory()
        self.addCleanup(fixture.cleanup)
        self.root = Path(fixture.name)
        self.work = self.root / 'work'
        self.work.mkdir(mode=0o700)
        self.parent = self.root / 'runner-temp'
        self.parent.mkdir()
        self.final = self.parent / 'receipt-run-attempt'
        self.stage = self.parent / '.receipt-stage'
        self.stage.mkdir(mode=0o700)
        for name in NAMES:
            path = self.stage / name
            path.write_text('{"fixture": true}\n')
            path.chmod(0o600)
        (self.work / 'raw.json').write_text('private fixture')

    def run_wrapper_tail(self, tail, keep='0'):
        prelude = '''ROOT=$1
TMP=$2
RECEIPT_STAGE=$3
EVIDENCE_DIR=$4
MUNINN_UPDATER_SMOKE_KEEP=$5
milestone=receipt
receipt_ready=1
'''
        return subprocess.run(['bash', '-c', HANDLER + prelude + tail, 'fixture',
                               str(ROOT), str(self.work), str(self.stage), str(self.final), keep],
                              capture_output=True)

    def test_promotes_only_after_feed_and_workspace_cleanup(self):
        result = self.run_wrapper_tail('''SERVER=123
kill() { [[ ! -e "$EVIDENCE_DIR" && -d "$TMP" ]]; }
wait() { [[ ! -e "$EVIDENCE_DIR" && -d "$TMP" ]] || return 1; return 143; }
python3() { [[ ! -e "$TMP" && ! -e "$EVIDENCE_DIR" ]] || return 1; command python3 "$@"; }
''')
        self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
        self.assertFalse(self.work.exists())
        self.assertFalse(self.stage.exists())
        self.assertEqual({path.name for path in self.final.iterdir()}, set(NAMES))
        self.assertEqual(stat.S_IMODE(self.final.stat().st_mode), 0o700)
        for name in NAMES:
            self.assertEqual((self.final / name).read_bytes(), b'{"fixture": true}\n')
            self.assertEqual(stat.S_IMODE((self.final / name).stat().st_mode), 0o600)

    def test_workspace_cleanup_failure_never_promotes(self):
        result = self.run_wrapper_tail('''rm() {
  [[ "$2" != "$TMP" ]] || return 9
  command rm "$@"
}
''')
        self.assertEqual(result.returncode, 9)
        self.assertTrue(self.work.exists())
        self.assertFalse(self.final.exists())
        self.assertFalse(self.stage.exists())
        self.assertEqual(result.stdout, b'::error title=Native signed updater smoke::cleanup\n')

    def test_feed_cleanup_failure_never_promotes_even_with_keep(self):
        result = self.run_wrapper_tail('''SERVER=123
kill() { return 0; }
wait() { return 2; }
''', keep='1')
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(self.work.exists())
        self.assertFalse(self.final.exists())
        self.assertFalse(self.stage.exists())
        self.assertEqual(result.stdout, b'::error title=Native signed updater smoke::cleanup\n')

    def test_failed_run_with_staged_receipt_never_promotes(self):
        result = self.run_wrapper_tail('exit 17\n')
        self.assertEqual(result.returncode, 17)
        self.assertFalse(self.final.exists())
        self.assertFalse(self.stage.exists())

    def test_requested_receipt_without_validation_fails_closed(self):
        result = self.run_wrapper_tail('receipt_ready=\n')
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.final.exists())
        self.assertFalse(self.stage.exists())

    def test_keep_retains_raw_workspace_without_exporting_it(self):
        result = self.run_wrapper_tail('', keep='1')
        self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
        self.assertTrue((self.work / 'raw.json').is_file())
        self.assertFalse(self.stage.exists())
        self.assertEqual({path.name for path in self.final.iterdir()}, set(NAMES))

    def test_preexisting_stale_destination_is_not_rewritten_or_removed(self):
        self.final.mkdir()
        stale = self.final / 'evidence.json'
        stale.write_text('stale')
        result = self.run_wrapper_tail('receipt_ready=\nprepare_receipt_destination\n')
        self.assertEqual(result.returncode, 2)
        self.assertEqual(list(self.final.iterdir()), [stale])
        self.assertEqual(stale.read_text(), 'stale')
        self.assertFalse(self.stage.exists())

    def test_collision_at_promotion_leaves_winner_untouched(self):
        for collision in ('empty_directory', 'file', 'dangling_link'):
            with self.subTest(collision=collision):
                self.assertFalse(os.path.lexists(self.final))
                self.stage.mkdir(mode=0o700, exist_ok=True)
                for name in NAMES:
                    (self.stage / name).write_text('true\n')
                create = {'empty_directory': 'mkdir "$EVIDENCE_DIR"',
                          'file': 'echo winner > "$EVIDENCE_DIR"',
                          'dangling_link': 'ln -s missing "$EVIDENCE_DIR"'}[collision]
                result = self.run_wrapper_tail('prepare_receipt_destination\n' + create + '\n')
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.stage.exists())
                self.assertEqual(result.stdout, b'::error title=Native signed updater smoke::receipt\n')
                if collision == 'empty_directory':
                    self.assertEqual(list(self.final.iterdir()), [])
                    self.final.rmdir()
                else:
                    if collision == 'file':
                        self.assertEqual(self.final.read_text(), 'winner\n')
                    else:
                        self.assertEqual(os.readlink(self.final), 'missing')
                    self.final.unlink()
