"""Static fail-closed checks for the protected production release workflow."""
import json
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

import release_candidate as candidate

ROOT = Path(__file__).resolve().parents[1]


class ProductionReleaseContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workflow = (ROOT / ".github/workflows/release.yml").read_text()
        cls.checks = (ROOT / ".github/workflows/check.yml").read_text()
        cls.dagger_checks = (ROOT / "ci/dagger/check/main.dang").read_text()
        cls.signer = (ROOT / "build/sign-notarize-macos.sh").read_text()

    def test_protected_main_version_tag_and_publish_gates_remain(self):
        for snippet in ("if: github.ref == 'refs/heads/main'", "name: muninn-release",
                        "test \"$INPUT_TAG\" = \"v$INPUT_VERSION\"",
                        "test \"$tag_commit\" = \"$GITHUB_SHA\"",
                        "if: github.ref == 'refs/heads/main' && inputs.publish",
                        "needs: prepare", "gh release view \"$INPUT_TAG\"",
                        "GH_REPO: ${{ github.repository }}"):
            self.assertIn(snippet, self.workflow)
        self.assertIn("workflow_dispatch:", self.workflow)
        self.assertNotRegex(self.workflow, r"(?m)^\s+release:\s*create")

    def test_credential_preflight_precedes_signing(self):
        preflight = self.workflow.index("Fail-closed Apple signing credential preflight")
        signing = self.workflow.index("Sign, notarize, staple and assess production app")
        self.assertLess(preflight, signing)
        names = re.findall(r"APPLE_[A-Z0-9_]+", self.signer.split("for n in ", 1)[1].split("; do", 1)[0])
        self.assertEqual(len(names), 6)
        for name in names:
            self.assertIn(name, self.workflow[preflight:signing])

    def test_notarization_precedes_archive_and_updater_signing(self):
        notarize = self.workflow.index("build/sign-notarize-macos.sh")
        archive = self.workflow.index("Create final Tauri-compatible archive, sign and verify")
        signer = self.workflow.index("signer sign Muninn.app.tar.gz")
        self.assertLess(notarize, archive)
        self.assertLess(archive, signer)
        self.assertIn("rm -f Muninn.app.tar.gz Muninn.app.tar.gz.sig", self.workflow)
        self.assertIn("stapler staple", self.signer)

    def test_archive_version_check_resolves_helper_from_output_directory(self):
        archive = self.workflow.split("Create final Tauri-compatible archive, sign and verify", 1)[1]
        archive = archive.split("Prepare corresponding source archives", 1)[0]
        command = next(line.strip() for line in archive.splitlines() if " check-version " in line)
        env = dict(os.environ, GITHUB_WORKSPACE=str(ROOT), bundle_version="0.2.14", INPUT_VERSION="0.2.14")
        with tempfile.TemporaryDirectory() as output:
            completed = subprocess.run(["bash", "-c", command], cwd=output, env=env, text=True, capture_output=True)
            self.assertEqual(completed.returncode, 0, completed.stderr)
            env["bundle_version"] = "0.2.13"
            mismatch = subprocess.run(["bash", "-c", command], cwd=output, env=env, text=True, capture_output=True)
            self.assertNotEqual(mismatch.returncode, 0, "version mismatch must still block release")
            old_command = 'python3 build/updater_release.py check-version "$bundle_version" "$INPUT_VERSION"'
            old = subprocess.run(["bash", "-c", old_command], cwd=output, env=env, text=True, capture_output=True)
            self.assertNotEqual(old.returncode, 0, "the old relative path must reproduce the failure")

    def test_ad_hoc_mode_is_explicit_and_keeps_updater_verification(self):
        self.assertIn("default: developer-id", self.workflow)
        preflight = self.workflow.split("Fail-closed Apple signing credential preflight", 1)[1]
        self.assertIn("if: inputs.apple_signing == 'developer-id'", preflight.split("env:", 1)[0])
        notarize = self.workflow.split("Sign, notarize, staple and assess production app", 1)[1]
        self.assertIn("if: inputs.apple_signing == 'developer-id'", notarize.split("env:", 1)[0])
        ad_hoc = self.workflow.split("Record explicitly selected ad-hoc signing", 1)[1].split("Create final Tauri-compatible", 1)[0]
        self.assertIn("if: inputs.apple_signing == 'ad-hoc'", ad_hoc)
        self.assertIn("codesign --verify --deep --strict", ad_hoc)
        self.assertIn("No Developer ID identity, notarization or Gatekeeper acceptance is claimed", ad_hoc)
        archive = self.workflow.split("Create final Tauri-compatible archive, sign and verify", 1)[1]
        self.assertIn("signer sign Muninn.app.tar.gz", archive)
        self.assertIn("minisign -Vm Muninn.app.tar.gz", archive)

    def test_review_keeps_corresponding_source_evidence_and_updater_signature(self):
        for asset in ("corresponding-source/**", "signing-notarization-evidence.txt"):
            self.assertIn(asset, self.workflow)
        self.assertIn("build/release_sources.py prepare", self.workflow)
        self.assertIn("build/package-dmg.sh", self.workflow)
        self.assertIn("${{ runner.temp }}/muninn/Muninn.app.tar.gz.sig", self.workflow)

    def test_publish_keeps_only_the_dmg_and_required_updater_files(self):
        block = self.workflow.split('Upload the DMG and required updater files only', 1)[1]
        script = re.sub(r'(?m)^          ', '', block.split('run: |', 1)[1])
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            assets = root / 'release-assets'
            assets.mkdir()
            for name in ('Muninn_0.2.14_macos-arm64.dmg', 'unexpected.dmg', 'latest.json',
                         'Muninn.app.tar.gz', 'Muninn.app.tar.gz.sig', 'SHA256SUMS', 'source.tar.xz'):
                (assets / name).write_text('fixture')
            binary = root / 'bin'
            binary.mkdir()
            gh = binary / 'gh'
            gh.write_text('#!/usr/bin/env python3\nimport json,os,sys\n'
                          'with open(os.environ["GH_CALLS"],"a") as f: f.write(json.dumps(sys.argv[1:])+"\\n")\n')
            gh.chmod(0o755)
            calls = root / 'calls.jsonl'
            env = dict(os.environ, PATH=str(binary) + os.pathsep + os.environ['PATH'],
                       GH_CALLS=str(calls), INPUT_TAG='v0.2.14', INPUT_VERSION='0.2.14')
            completed = subprocess.run(['bash', '-c', script], cwd=root, env=env, text=True, capture_output=True)
            self.assertEqual(completed.returncode, 0, completed.stderr)
            uploads = [json.loads(line) for line in calls.read_text().splitlines()
                       if json.loads(line)[:2] == ['release', 'upload']]
            self.assertEqual(uploads, [['release', 'upload', 'v0.2.14',
                                       'release-assets/Muninn_0.2.14_macos-arm64.dmg',
                                       'release-assets/latest.json', 'release-assets/Muninn.app.tar.gz', '--clobber']])
            (assets / 'Muninn_0.2.14_macos-arm64.dmg').unlink()
            calls.write_text('')
            rejected = subprocess.run(['bash', '-c', script], cwd=root, env=env, text=True, capture_output=True)
            self.assertNotEqual(rejected.returncode, 0, 'missing DMG must block upload')
            self.assertFalse(any(json.loads(line)[:2] == ['release', 'upload']
                                 for line in calls.read_text().splitlines()))
            (assets / 'Muninn_0.2.14_macos-arm64.dmg').write_text('fixture')
            (assets / 'latest.json').unlink()
            calls.write_text('')
            rejected = subprocess.run(['bash', '-c', script], cwd=root, env=env, text=True, capture_output=True)
            self.assertNotEqual(rejected.returncode, 0, 'missing updater manifest must block upload')
            self.assertFalse(any(json.loads(line)[:2] == ['release', 'upload']
                                 for line in calls.read_text().splitlines()))

    def test_hosted_checks_run_contract_test(self):
        self.assertIn("version: 1.0.0-beta.25", self.checks)
        self.assertIn("run: dagger --progress logs check", self.checks)
        self.assertNotIn("args: checks --source .", self.checks)
        self.assertNotIn("module: ./ci/dagger/check", self.checks)
        for check in ("coreTests", "desktopTests", "javascript", "packaging", "taplo", "typos"):
            self.assertRegex(self.dagger_checks, rf"pub {check}: Void @check")
        self.assertIn("create-check --root", self.checks)
        self.assertIn("muninn-check-candidate-${{ github.run_id }}-${{ github.run_attempt }}", self.checks)
        self.assertIn("python3 -m unittest discover -s build -p 'test_*.py' -v", self.dagger_checks)

    def test_cache_export_cannot_create_a_success_receipt(self):
        export = self.dagger_checks.split("pub exportCargoCache", 1)[1]
        self.assertNotIn("@check", export)
        self.assertNotIn("create-check", export)
        self.assertIn('"MUNINN_CACHE_EXPORT_NONCE", nonce', export)
        self.assertNotIn("GITHUB_RUN_ID", self.dagger_checks.split("pub exportCargoCache", 1)[0])
        self.assertLess(self.checks.index("run: dagger --progress logs check"),
                        self.checks.index("create-check --root"))
        # Cache salvage is allowed to fail independently, but never the
        # Dagger tests or the source-bound check receipt.
        check = self.checks.split("- name: Rust, JavaScript, packaging, and publication checks", 1)[1].split("- name: Retrieve bounded failed-check diagnostics", 1)[0]
        receipt = self.checks.split("- name: Record Dagger check receipt", 1)[1]
        self.assertNotRegex(check, r"(?m)^\s+continue-on-error:\s*true")
        self.assertNotRegex(receipt, r"(?m)^\s+continue-on-error:\s*true")
        salvage = self.checks.split("- name: Export Linux Cargo cache after a failed check (bounded)", 1)[1].split("- name: Preserve compiled Cargo cache", 1)[0]
        self.assertIn("continue-on-error: true", salvage)
        self.assertIn("steps.dagger-checks.outcome == 'failure'", salvage)

    def test_receipt_pipeline_identity_matches_committed_dagger_configuration(self):
        pipeline = candidate.DAGGER_CHECK_PIPELINE
        workspace = tomllib.loads((ROOT / pipeline["workspace"]).read_text())
        module = tomllib.loads((ROOT / pipeline["module"] / "dagger-module.toml").read_text())
        self.assertEqual(workspace["modules"]["muninn-ci"]["source"], "./" + pipeline["module"])
        self.assertEqual(module["engineVersion"], "v" + pipeline["version"])
        self.assertEqual(module["runtime"]["source"], "dang")
        self.assertEqual(pipeline["command"], "dagger check")
        self.assertIn("version: " + pipeline["version"], self.checks)
        for policy_path in candidate.CHECK_POLICY_PATHS:
            self.assertTrue((ROOT / policy_path).is_file(), policy_path)


if __name__ == "__main__":
    unittest.main()
