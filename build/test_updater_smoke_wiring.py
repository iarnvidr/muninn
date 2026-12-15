#!/usr/bin/env python3
"""Regression checks for native updater smoke bundle, tamper, and receipt wiring."""
import pathlib
import re

try:
    import yaml
except ImportError:
    yaml = None

ROOT = pathlib.Path(__file__).resolve().parents[1]
script = (ROOT / "build/updater-smoke/run-macos.sh").read_text()
assert '"$TMP/healthy/Muninn.app"' in script
assert '"$TMP/tampered/Muninn.app"' in script
assert 'mkdir -p "$TMP/data" "$TMP/feed" "$TMP/e2e" "$TMP/home" "$TMP/healthy" "$TMP/tampered"' in script
assert re.search(r'for bundle in .*healthy/Muninn\.app.*tampered/Muninn\.app', script)
assert 'Set :CFBundleShortVersionString $OLD' in script
assert 'codesign --force --deep --sign - "$bundle"' in script
assert "archive=p/'feed/Muninn.app.tar.gz'" in script
assert "source=p/'new/Muninn.app.tar.gz'" in script
assert "b[len(b)//2]^=1; archive.write_bytes(b)" in script
assert "feed['version']=version" not in script
assert "tampered-feed" not in script and "replace('/Muninn.app.tar.gz'" not in script
assert 'driver.py" healthy "$TMP" "$TMP/healthy/Muninn.app"' in script
assert 'driver.py" tampered "$TMP" "$TMP/tampered/Muninn.app"' in script
# The verifier writes to a private sibling, not to the upload destination or
# into the raw workspace. Mark the staged receipt ready only after validation.
cleanup, exit_trap, main = script.partition("\ntrap cleanup EXIT\n")
assert exit_trap, "receipt promotion must be wired to the EXIT cleanup trap"
assert '\nset -euo pipefail\n' in cleanup, "a failed verifier must not mark the stage ready"
cleanup = cleanup.split("\ncleanup() {\n", 1)[1]
main = "\n".join(line for line in main.splitlines() if not line.lstrip().startswith("#"))
staging = '''if [[ -n "$EVIDENCE_DIR" ]]; then
  RECEIPT_STAGE="$(umask 077; mktemp -d "$EVIDENCE_PARENT/.muninn-updater-receipt.XXXXXX" 2>/dev/null)"
  (umask 077; python3 "$ROOT/build/updater-smoke/verify_evidence.py" "$TMP" "$RECEIPT_STAGE")
  receipt_ready=1
else
  (umask 077; python3 "$ROOT/build/updater-smoke/verify_evidence.py" "$TMP")
fi'''
assert main.rstrip().endswith(staging), "validate into a private sibling, then leave publication to EXIT cleanup"
assert (main.index('EVIDENCE_DIR="${MUNINN_UPDATER_SMOKE_EVIDENCE_DIR:-}"')
        < main.index('\n  prepare_receipt_destination\n')
        < main.index('driver.py" healthy') < main.index('driver.py" tampered')
        < main.index('\nstop_feed\n') < main.index(staging))

# Receipt lifecycle tests exercise cleanup failures and exclusive promotion.
# Here, pin their wiring to the real runner: promotion follows feed/workspace
# cleanup and must fail closed if validation or promotion did not succeed.
promotion = '''  if (( rc == 0 )) && [[ -n "$EVIDENCE_DIR" ]]; then
    milestone=receipt
    if [[ -n "$receipt_ready" ]]; then
      python3 "$ROOT/build/updater-smoke/promote_receipt.py" "$RECEIPT_STAGE" "$EVIDENCE_DIR" || rc=$?
    else
      rc=1
    fi
  fi'''
assert promotion in cleanup, "promote only a validated stage on successful cleanup"
discard = '''  if (( rc != 0 )) && [[ -n "$RECEIPT_STAGE" ]]; then
    rm -rf "$RECEIPT_STAGE" 2>/dev/null || :
  fi'''
assert (cleanup.index('if ! stop_feed') < cleanup.index('rm -rf "$TMP"')
        < cleanup.index(promotion) < cleanup.index(discard) < cleanup.index('exit "$rc"'))
assert script.count('promote_receipt.py') == 1, "promotion must occur only in EXIT cleanup"

# Inspect the actual workflow step structure rather than accepting a stray runner path.
workflow_text = (ROOT / ".github/workflows/macos.yml").read_text()
if yaml:
    workflow = yaml.safe_load(workflow_text)
    steps = workflow["jobs"]["native-package"]["steps"]
    by_id = {step.get("id"): step for step in steps}
else:
    # Narrow fallback parser for environments without PyYAML.
    native = workflow_text.split("  native-package:", 1)[1]
    steps = []
    current = None
    for line in native.splitlines():
        if re.match(r"^      - ", line):
            if current is not None:
                steps.append(current)
            current = {"raw": line}
        elif current is not None:
            current["raw"] += "\n" + line
    if current is not None:
        steps.append(current)
    by_id = {}
    for step in steps:
        match = re.search(r"^      - id: ([^\n]+)", step["raw"], re.M)
        if match:
            by_id[match.group(1)] = step
prepare = by_id.get("updater-smoke")
assert prepare is not None, "separate updater-smoke workflow step is missing"
debug_prep = by_id.get("prepare-debug-smoke")
assert debug_prep is not None, "debug bundle preparation step id is missing"
expected_condition = "${{ !cancelled() && steps['prepare-debug-smoke'].outcome == 'success' }}"
ui_name = "Native UI interaction smoke (debug bundle only)"
debug_prep_name = "Prepare isolated debug bundle for native smokes"
if yaml:
    ui = next(step for step in steps if step.get("name") == ui_name)
    assert debug_prep["name"] == debug_prep_name
    assert prepare.get("if") == expected_condition
    assert ui.get("if") == expected_condition
    assert "continue-on-error" not in prepare and "continue-on-error" not in ui
else:
    ui = next(step for step in steps if f"      - name: {ui_name}\n" in step["raw"])
    assert f"        name: {debug_prep_name}\n" in debug_prep["raw"]
    assert f"\n        if: {expected_condition}\n" in prepare["raw"]
    assert f"\n        if: {expected_condition}\n" in ui["raw"]
    assert not re.search(r"^\s*continue-on-error:", prepare["raw"], re.M)
    assert not re.search(r"^\s*continue-on-error:", ui["raw"], re.M)
assert steps.index(debug_prep) < steps.index(prepare) < steps.index(ui)

receipt_name = "muninn-updater-evidence-${{ github.run_id }}-${{ github.run_attempt }}"
receipt_directory = "${{ runner.temp }}/" + receipt_name
receipt_condition = "${{ !cancelled() && steps['updater-smoke'].outcome == 'success' }}"
receipt_paths = [f"{receipt_directory}/{name}.json" for name in ("healthy-result", "tampered-result", "evidence")]
upload, receipt = by_id["upload"], by_id["upload-updater-evidence"]
assert steps.index(prepare) < steps.index(receipt)
if yaml:
    assert "bash build/updater-smoke/run-macos.sh" in prepare["run"]
    assert prepare["env"]["MUNINN_UPDATER_SMOKE_APP"] == "${{ runner.temp }}/muninn-debug-smoke/Muninn.app"
    assert prepare["env"]["MUNINN_UPDATER_SMOKE_EVIDENCE_DIR"] == receipt_directory
    assert upload["if"] == "always()"
    assert receipt["if"] == receipt_condition
    assert receipt["uses"].startswith("actions/upload-artifact@")
    assert receipt["with"]["name"] == receipt_name
    assert receipt["with"]["if-no-files-found"] == "error"
    upload_paths = upload["with"]["path"].splitlines()
    actual_receipt_paths = receipt["with"]["path"].splitlines()
    debug_prep_run = debug_prep["run"]
else:
    raw = prepare["raw"]
    assert "bash build/updater-smoke/run-macos.sh" in raw
    assert "MUNINN_UPDATER_SMOKE_APP: ${{ runner.temp }}/muninn-debug-smoke/Muninn.app" in raw
    assert f"MUNINN_UPDATER_SMOKE_EVIDENCE_DIR: {receipt_directory}\n" in raw
    assert "\n        if: always()\n" in upload["raw"]
    assert f"\n        if: {receipt_condition}\n" in receipt["raw"]
    assert "\n        uses: actions/upload-artifact@" in receipt["raw"]
    assert f"          name: {receipt_name}\n" in receipt["raw"]
    assert "          if-no-files-found: error\n" in receipt["raw"]

    def upload_path_lines(step):
        block = re.search(r"^          path: \|\n((?: {12}[^\n]*\n| *\n)+)", step["raw"], re.M)
        assert block is not None, "expected a literal artifact path block"
        return [line.strip() for line in block.group(1).splitlines() if line.strip()]

    upload_paths = upload_path_lines(upload)
    actual_receipt_paths = upload_path_lines(receipt)
    debug_prep_run = debug_prep["raw"]

assert actual_receipt_paths == receipt_paths, "upload only the three explicit receipt JSON files"
# Keep the always-run upload in the separate release and UI output roots;
# a runner.temp-wide glob would bypass the receipt step's success check.
artifact_root = "${{ runner.temp }}/"
diagnostic_dirs = ("muninn-release-evidence", "muninn-debug-ui-evidence")
for directory in diagnostic_dirs:
    assert f"{artifact_root}{directory}/**" in upload_paths
upload_roots = tuple(f"{artifact_root}{directory}/" for directory in ("muninn", *diagnostic_dirs))
assert all(path.startswith(upload_roots) and "muninn-updater-evidence" not in path
           and ".." not in path.split("/") for path in upload_paths), (
    "always-run upload must not collect updater receipts"
)
assert 'ditto "$RUNNER_TEMP/muninn/Muninn.app" "$app"' in debug_prep_run
assert 'cp "$debug_binary" "$app/Contents/MacOS/$exe"' in debug_prep_run
print('PASS: updater smoke wiring preserves real .app roots and serves tamper bytes at signed in-feed URL')
print('PASS: independent updater-smoke step runs after debug preparation, before native UI')
print('PASS: updater receipt is staged privately, promoted after cleanup, and uploaded only on updater success')
