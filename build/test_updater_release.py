import json, unittest, sys, tempfile, os
from pathlib import Path
import subprocess
sys.path.insert(0, str(Path(__file__).parent))
from updater_release import MAX_NOTES_SIZE, stable, make_feed, release_notes, truncate_notes, validate_feed, verify_source_version

class UpdaterReleaseTests(unittest.TestCase):
    def test_stable_only(self):
        self.assertTrue(stable('1.2.3'))
        for x in ('1.2.3-preview.1','v1.2.3','1.2','1.2.03','1.2.3+meta'): self.assertFalse(stable(x), x)
    def test_bundle_version_matches_requested(self):
        verify_source_version("1.2.3", "1.2.3")
        for bundle, requested in (("1.2.4", "1.2.3"), ("1.2.3-beta", "1.2.3"), ("1.2.3", "1.2.3-beta")):
            with self.assertRaises(ValueError): verify_source_version(bundle, requested)
    def test_valid_feed(self):
        f=make_feed('1.2.3','https://github.com/o/r/releases/download/v1.2.3/Muninn.app.tar.gz','signed')
        self.assertEqual(f['platforms']['darwin-aarch64']['url'].split('/')[-1], 'Muninn.app.tar.gz')
        validate_feed(f)
    def test_malformed_schema(self):
        for f in ({}, {'platforms':[]}, {'version':'1.2.3','notes':'x','platforms':{'darwin-aarch64':{'url':'http://x/Muninn.app.tar.gz','signature':'s'}}}, {'version':'1.2.3','notes':'x','platforms':{'darwin-aarch64':{'url':'https://x/Muninn.app.tar.gz'}}}):
            with self.assertRaises(ValueError): validate_feed(f)
    def test_generate_feed_notes_date_fallback_and_truncation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            notes = root / "notes"
            notes.mkdir()
            note = "# Muninn 1.2.3\n\nRelease details.\n"
            (notes / "1.2.3.md").write_text(note)
            output = root / "latest.json"
            command = [sys.executable, str(Path(__file__).parent / "updater_release.py"),
                       "generate", "1.2.3", "https://github.com/o/r/releases/download/v1.2.3/Muninn.app.tar.gz",
                       "signed", str(output), "--notes-dir", str(notes)]
            unset_env = os.environ.copy()
            unset_env.pop("SOURCE_DATE", None)
            subprocess.run(command, env=unset_env, check=True)
            feed = json.loads(output.read_text())
            self.assertEqual(feed["notes"], note)
            self.assertIsNone(feed["pub_date"])
            empty_cli = subprocess.run(command + ["--source-date", ""], capture_output=True, text=True)
            self.assertNotEqual(empty_cli.returncode, 0)
            self.assertIn("pub_date", empty_cli.stderr)
            empty_env = dict(os.environ, SOURCE_DATE="")
            env_result = subprocess.run(command, env=empty_env, capture_output=True, text=True)
            self.assertNotEqual(env_result.returncode, 0)
            self.assertIn("pub_date", env_result.stderr)
            subprocess.run(command + ["--source-date", "2025-03-04T05:06:07Z"], check=True)
            feed = json.loads(output.read_text())
            self.assertEqual(feed["pub_date"], "2025-03-04T05:06:07Z")
            (notes / "1.2.3.md").unlink()
            subprocess.run(command, check=True)
            self.assertEqual(json.loads(output.read_text())["notes"], "Muninn 1.2.3")
            for empty_notes in ("", " \t\n"):
                (notes / "1.2.3.md").write_text(empty_notes)
                self.assertEqual(release_notes("1.2.3", notes), "Muninn 1.2.3")
            (notes / "1.2.3.md").write_text("line\n" * 5000)
            subprocess.run(command, check=True)
            feed = json.loads(output.read_text())
            self.assertLessEqual(len(feed["notes"].encode()), 16 * 1024)
            self.assertTrue(feed["notes"].endswith("[Full release notes](https://github.com/iarnvidr/muninn/releases/tag/v1.2.3)"))
            suffix = "\n\n[Full release notes](https://github.com/iarnvidr/muninn/releases/tag/v1.2.3)"
            for source, expected_nonempty in (
                ("\n" + "long line " * 2000, True),
                ("a" * 20000, True),
                ("a" * (MAX_NOTES_SIZE - len(suffix.encode()) - 1) + "€" + "b" * 1000, True),
                ("first line\n" + "second line " * 2000 + "\nthird line", True),
            ):
                (notes / "1.2.3.md").write_text(source)
                result = release_notes("1.2.3", notes)
                result.encode("utf-8").decode("utf-8")
                self.assertLessEqual(len(result.encode("utf-8")), MAX_NOTES_SIZE)
                self.assertTrue(result.endswith(suffix))
                self.assertTrue(result[:-len(suffix)])
            (notes / "1.2.3.md").write_text("first line\n" + "second line " * 2000 + "\nthird line")
            self.assertEqual(release_notes("1.2.3", notes).split(suffix)[0], "first line")

    def test_truncate_notes_edge_cases_and_randomized_inputs(self):
        import random
        suffix = "\n\n[Full release notes](https://github.com/iarnvidr/muninn/releases/tag/v1.2.3)"
        cases = (
            ("\n" + "x" * (MAX_NOTES_SIZE * 2), "leading newline and long line", True),
            ("first line\n" + "second line " * MAX_NOTES_SIZE + "\nlast", "multi-line", True),
            ("x" * (MAX_NOTES_SIZE * 2), "single long line", True),
            ("a" * (MAX_NOTES_SIZE - len(suffix.encode()) - 1) + "€" + "b" * 1000, "multibyte boundary", True),
            (" \t\n" * MAX_NOTES_SIZE, "whitespace fallback", False),
        )
        for source, label, expect_prefix in cases:
            with self.subTest(case=label):
                result = truncate_notes(source, "1.2.3")
                body = result[:-len(suffix)]
                self.assertTrue(body)
                self.assertLessEqual(len(result.encode("utf-8")), MAX_NOTES_SIZE)
                self.assertEqual(result.encode("utf-8").decode("utf-8"), result)
                if expect_prefix:
                    self.assertTrue(body)
                else:
                    self.assertEqual(body, "Muninn 1.2.3")
        rng = random.Random(144)
        alphabet = ["\n", " ", "x", "y" * 200, "é", "€"]
        for _ in range(100):
            source = "".join(rng.choice(alphabet) for _ in range(rng.randrange(1, 200)))
            result = truncate_notes(source, "1.2.3")
            encoded = result.encode("utf-8")
            self.assertTrue(result)
            self.assertEqual(encoded.decode("utf-8"), result)
            self.assertLessEqual(len(encoded), MAX_NOTES_SIZE)

    def test_release_notes_rejects_traversal_version(self):
        from unittest.mock import patch
        with patch.object(Path, "read_text") as read_text:
            with self.assertRaises(ValueError): release_notes("../../etc/passwd", "/tmp/release-notes")
            read_text.assert_not_called()

    def test_empty_and_invalid_source_dates_are_rejected(self):
        for pub_date in ("", "not-a-date", "2025-03-04", "2025-03-04T05:06:07"):
            with self.subTest(pub_date=pub_date):
                with self.assertRaisesRegex(ValueError, "pub_date must be an RFC 3339 UTC timestamp"):
                    make_feed("1.2.3", "https://example/Muninn.app.tar.gz", "signed", pub_date)

    def test_validate_feed_requires_strict_utc_timestamp(self):
        feed = make_feed("1.2.3", "https://example/Muninn.app.tar.gz", "signed",
                         "2025-03-04T05:06:07Z")
        validate_feed(feed)
        for pub_date in ("2025-03-04 05:06:07Z", "2025-03-04", "2025-03-04T05:06:07"):
            with self.subTest(pub_date=pub_date):
                invalid_feed = dict(feed, pub_date=pub_date)
                with self.assertRaisesRegex(ValueError, "pub_date must be an RFC 3339 UTC timestamp"):
                    validate_feed(invalid_feed)

    def test_path_and_signature_requirements(self):
        with self.assertRaises(ValueError): make_feed('1.2.3','file:///tmp/app.tar.gz','sig')
        with self.assertRaises(ValueError): make_feed('1.2.3','https://example/app.tar.gz','')
        with self.assertRaises(ValueError): make_feed('1.2.3-preview.1','https://example/app.tar.gz','sig')

class UpdaterFeedRefreshTests(unittest.TestCase):
    def setUp(self):
        from unittest.mock import Mock
        from refresh_updater_feed import refresh
        self.refresh = refresh
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.manifest = Path(tmp.name) / "latest.json"
        self.manifest.write_text('{"version":"1.2.3"}\n', encoding="utf-8")
        self.product = dict(tagName="v1.2.3", isDraft=False, isPrerelease=True)
        self.feed = dict(tagName="updater-feed", isDraft=False, isPrerelease=False,
                         assets=[{"name": "latest.json"}])
        self.current = '{"version":"1.2.2"}'
        self.run_gh = Mock(side_effect=self.fake_gh)

    def fake_gh(self, args, **kwargs):
        command, tag = args[2:4]
        if command == "view":
            value = json.dumps(self.product if tag == "v1.2.3" else self.feed)
        elif command == "download":
            if isinstance(self.current, Exception):
                raise self.current
            value = self.current
        else:
            value = ""
        return subprocess.CompletedProcess(args, 0, stdout=value)

    def commands(self):
        commands = []
        for call in self.run_gh.call_args_list:
            args = call.args[0]
            self.assertEqual(args[:2], ["gh", "release"])
            self.assertEqual(args[-2:], ["--repo", "iarnvidr/muninn"])
            commands.append(args[2:-2])
        return commands

    def test_exact_product_manifest_updates_only_existing_feed(self):
        self.assertTrue(self.refresh(self.manifest, "v1.2.3", self.run_gh))
        self.assertEqual(self.commands(), [
            ["view", "v1.2.3", "--json", "tagName,isDraft,isPrerelease"],
            ["view", "updater-feed", "--json", "tagName,isDraft,isPrerelease,assets"],
            ["download", "updater-feed", "--pattern", "latest.json", "--output", "-"],
            ["upload", "updater-feed", str(self.manifest), "--clobber"],
            ["edit", "updater-feed", "--latest"],
        ])
        self.assertEqual(self.manifest.read_bytes(), b'{"version":"1.2.3"}\n')

    def test_newer_feed_is_not_overwritten(self):
        self.current = '{"version":"1.2.10"}'
        self.assertFalse(self.refresh(self.manifest, "v1.2.3", self.run_gh))
        self.assertEqual([cmd[0] for cmd in self.commands()], ["view", "view", "download"])

    def test_stable_and_draft_products_leave_feed_untouched(self):
        for draft, prerelease in ((False, False), (True, True)):
            with self.subTest(draft=draft, prerelease=prerelease):
                self.run_gh.reset_mock()
                self.product.update(isDraft=draft, isPrerelease=prerelease)
                self.assertFalse(self.refresh(self.manifest, "v1.2.3", self.run_gh))
                self.assertEqual([cmd[0] for cmd in self.commands()], ["view"])

    def test_rejects_feed_with_unsafe_flags(self):
        for draft, prerelease in ((False, True), (True, False)):
            with self.subTest(draft=draft, prerelease=prerelease):
                self.run_gh.reset_mock()
                self.feed.update(isDraft=draft, isPrerelease=prerelease)
                with self.assertRaises(ValueError):
                    self.refresh(self.manifest, "v1.2.3", self.run_gh)
                self.assertEqual([cmd[0] for cmd in self.commands()], ["view", "view"])

    def test_missing_asset_is_repaired_but_download_failure_is_not_ignored(self):
        self.current = subprocess.CalledProcessError(1, ["gh", "release", "download"])
        with self.assertRaises(subprocess.CalledProcessError):
            self.refresh(self.manifest, "v1.2.3", self.run_gh)
        self.assertEqual([cmd[0] for cmd in self.commands()], ["view", "view", "download"])
        self.run_gh.reset_mock()
        self.feed["assets"] = []
        self.assertTrue(self.refresh(self.manifest, "v1.2.3", self.run_gh))
        self.assertEqual([cmd[0] for cmd in self.commands()], ["view", "view", "upload", "edit"])

    def test_workflows_refresh_only_after_product_publication(self):
        workflows = Path(__file__).resolve().parents[1] / ".github/workflows"
        preview = (workflows / "auto-preview-release.yml").read_text()
        protected = (workflows / "release.yml").read_text()
        refresh = "python3 build/refresh_updater_feed.py --manifest release-assets/latest.json"
        self.assertEqual(preview.count(f'bash build/publish_auto_preview.sh\n          {refresh} --target "$TAG"'), 2)
        self.assertIn(f'gh release upload "$INPUT_TAG" "${{assets[@]}}" --clobber\n          {refresh} --target "$INPUT_TAG"', protected)

if __name__=='__main__': unittest.main()
