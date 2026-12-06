import json
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]


class ReleaseVersionTest(unittest.TestCase):
    def test_workspace_versions_and_release_notes_match(self):
        manifest = (ROOT / "Cargo.toml").read_text()
        config = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())
        lock = (ROOT / "Cargo.lock").read_text()
        notes = (ROOT / "build/release-notes/0.2.33.md").read_text()
        self.assertRegex(manifest, r'\[workspace\.package\]\nversion = "0\.2\.33"')
        self.assertEqual(config["version"], "0.2.33")
        entries = re.findall(r'\[\[package\]\]\nname = "(muninn[^\"]*)"\nversion = "([^"]+)"([^\[]*)', lock)
        self.assertEqual(len(entries), 13)
        self.assertTrue(all(version == "0.2.33" and "source =" not in body
                            for _, version, body in entries))
        self.assertTrue(notes.startswith("# Muninn 0.2.33 — "))
        self.assertIn("### What has NOT been verified", notes)


if __name__ == "__main__":
    unittest.main()
