#!/usr/bin/env bash
# Native Apple Silicon packaging; no Docker, private SDK download or Tauri CLI.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(uname -s)" != Darwin || "$(uname -m)" != arm64 ]]; then
  echo "Run this script on an Apple Silicon Mac with Xcode Command Line Tools." >&2
  exit 2
fi
out="${1:-$PWD/dist}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
export MACOSX_DEPLOYMENT_TARGET=14.0
# Surface the failed phase without including command output in GitHub annotations.
report_phase_failure() {
  local status="$1" phase="$2"
  if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
    printf '::error::Native packaging phase failed: %s (exit %s)%s\n' \
      "$phase" "$status" "${3:+; Cargo-test subphase: $3}" || true
  fi
  exit "$status"
}
run_workspace_tests() (
  local log compile_marker=0 run_marker=0 subphase=unknown
  local -a result=(0 0)
  # Leave local/interactive output alone. Diagnostics are best effort in CI.
  if [[ "${GITHUB_ACTIONS:-}" != true || -t 2 ]] ||
    ! log="$(mktemp "${TMPDIR:-/tmp}/muninn-cargo-test.XXXXXXXX" 2>/dev/null)"; then
    cargo test --locked --workspace || report_phase_failure "$?" cargo_workspace_tests unknown
    return
  fi
  trap 'rm -f -- "$log" 2>/dev/null || true' EXIT
  # Mirror stderr to private scratch without filtering it or moving stdout.
  # If tee fails, keep draining Cargo's stderr and preserve Cargo's status.
  {
    cargo test --locked --workspace 2>&1 1>&3 3>&- |
      { tee "$log" || { cat; false; }; } >&2 2>/dev/null || result=("${PIPESTATUS[@]}")
  } 3>&1
  [[ "${result[0]}" != 0 ]] || return 0

  if [[ "${result[1]}" == 0 ]]; then
    # Recognize plain Cargo markers only. Test-run includes runner and rustdoc errors.
    LC_ALL=C grep -aEq '^error: (could not compile |failed to run custom build command for )`[^`]+`([[:space:]]|$)' "$log" 2>/dev/null || compile_marker=$?
    LC_ALL=C grep -aEq '^error: (test|doctest) failed(, to rerun pass `[^`]+`)?$' "$log" 2>/dev/null || run_marker=$?
    case "$compile_marker:$run_marker" in
      0:1) subphase=compile-or-build ;;
      1:0) subphase=test-run ;;
    esac
  fi
  report_phase_failure "${result[0]}" cargo_workspace_tests "$subphase"
)
run_workspace_tests
node --test src-tauri/test/*.test.js ui/test/*.test.js || report_phase_failure "$?" node_tests
python3 -m unittest discover -s build -p 'test_*.py' || report_phase_failure "$?" python_tests
cargo build --release --locked -p muninn --features custom-protocol --target aarch64-apple-darwin || report_phase_failure "$?" cargo_release_build
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
# Fetch only the requested architecture; no Intel downloads or lipo required.
python3 build/fetch_tools.py "$stage/tools" --arch arm64
app="$stage/Muninn.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/bin"
cp "${CARGO_TARGET_DIR:-target}/aarch64-apple-darwin/release/muninn" "$app/Contents/MacOS/muninn"
cp src-tauri/icons/icon.icns "$app/Contents/Resources/icon.icns"
cp "$stage/tools/arm64/"* "$app/Contents/Resources/bin/"
cp "$stage/tools/NOTICE.txt" "$app/Contents/Resources/bin/NOTICE.txt"
cp -R licenses "$app/Contents/Resources/licenses"
cp LICENSE "$app/Contents/Resources/licenses/Muninn-Apache-2.0.txt"
cp ui/fonts/*-OFL.txt "$app/Contents/Resources/licenses/"
cp ui/vendor/CYTOSCAPE-LICENSE "$app/Contents/Resources/licenses/CYTOSCAPE-LICENSE"
python3 build/license_inventory.py --collect "$app/Contents/Resources/licenses/rust" > "$app/Contents/Resources/licenses/rust-packages.json"
cp THIRD_PARTY_NOTICES.md "$app/Contents/Resources/THIRD_PARTY_NOTICES.md"
python3 build/native_info.py "$app"
# Apple's lipo takes the input file first: `lipo <file> -verify_arch <arch>`.
# (llvm-lipo also accepts the reverse order, so Linux never caught it.)
for tool in "$app/Contents/Resources/bin/"*; do
  [[ -x "$tool" ]] || continue
  codesign --force --sign - "$tool"
  lipo "$tool" -verify_arch arm64
done
codesign --force --sign - "$app"
codesign --verify --deep --strict --verbose=2 "$app" 2>&1 | tee "$out/verify-macos.txt"
lipo "$app/Contents/MacOS/muninn" -verify_arch arm64
version="$(python3 -c 'import json; print(json.load(open("src-tauri/tauri.conf.json"))["version"])')"
archive="Muninn_${version}_macos-arm64.zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$out/$archive"
(cd "$out" && shasum -a 256 "$archive" > "$archive.sha256")
# Keep the exact signed bundle available for the native smoke step as well as in the zip.
rm -rf "$out/Muninn.app"
ditto "$app" "$out/Muninn.app"
echo "$out/$archive"
