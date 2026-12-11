#!/usr/bin/env bash
# Hosted macOS WKWebView interaction smoke; requires a DEBUG .app bundle.
set -euo pipefail
stage=wrapper
annotate_failure() {
  [[ "$1" != 0 ]] || return 0
  local message milestone= timing= body= restored= reply= stage_file
  case "$stage" in
    bundle) message='Debug bundle preparation or verification failed.' ;;
    media) message='Native media fixture preparation or validation failed.' ;;
    driver)
      # Accept only a complete ASCII token at EOF, not a NUL or length limit.
      # The longest allowed token is reply:body:restored:lag:search-deadline-fixture-settled (55 bytes).
      stage_file="$scratch/driver-stage"
      if [[ -f "$stage_file" ]] &&
         LC_ALL=C IFS= read -r -d '' -n 56 milestone 2>/dev/null < "$stage_file"; then
        milestone=
      fi
      shopt -u nocasematch  # The private token must match exactly.
      # Strip observations only in the order emitted by the driver. Require
      # each prefix to accompany the appropriate allowlisted deadline stage.
      if [[ "$milestone" == reply:* ]]; then
        reply=' A regular reply file was observed after polling ended; it was not read or accepted.'
        milestone=${milestone#reply:}
      fi
      if [[ "$milestone" == body:* ]]; then
        body=' Successful Search body completion was also observed.'
        milestone=${milestone#body:}
      fi
      if [[ "$milestone" == restored:* ]]; then
        restored=' The persisted layout restore setter also completed.'
        milestone=${milestone#restored:}
      fi
      if [[ "$milestone" == lag:* ]]; then
        timing=' Substantial cumulative settle-timer lag was observed.'
        milestone=${milestone#lag:}
      fi
      if [[ ( -n "$reply" && "$milestone" != search-deadline-* ) ||
            ( -n "$restored" && "$milestone" != search-deadline-fixture-settled ) ||
            ( -n "$timing" && "$milestone" != search-deadline-fixture-* ) ]]; then
        milestone=
      fi
      if [[ -n "$body" ]]; then
        case "$milestone" in
          search-deadline-fixture-cleanup|search-deadline-fixture-restore|search-deadline-fixture-restored|search-deadline-fixture-settled) ;;
          *) milestone= ;;
        esac
      fi
      case "$milestone" in
        cookie-write) message='First cookie fixture bridge request could not be written.' ;;
        cookie-reply) message='First cookie fixture bridge reply handling failed.' ;;
        cookie-fixture) message='First cookie fixture assertion failed.' ;;
        feed-graph) message='Native UI feed graph fixture phase failed.' ;;
        feed-controls) message='Native UI feed controls phase failed.' ;;
        settings) message='Native UI Settings, sidebar or appearance phase failed.' ;;
        tab-keyboard) message='Native UI tab setup or keyboard checks failed.' ;;
        search-install) message='Native UI search fixture installation failed.' ;;
        search-publish) message='Native UI search command could not be published.' ;;
        search-deadline-command-present) message='Native UI search reply deadline expired; command file was still present.' ;;
        search-deadline-command-absent) message='Native UI search reply deadline expired; command file was absent.' ;;
        search-deadline-command-unknown) message='Native UI search reply deadline expired; command file status could not be checked.' ;;
        search-deadline-fixture-entered) message='Native UI search reply deadline expired; fixture entry was observed, but settlement was not observed.' ;;
        search-deadline-fixture-settings) message='Native UI search reply deadline expired; the first Settings transition returned.' ;;
        search-deadline-fixture-legacy-open) message='Native UI search reply deadline expired; legacy Search returned from opening.' ;;
        search-deadline-fixture-legacy-ready) message='Native UI search reply deadline expired; the legacy Search wait and normalization check completed.' ;;
        search-deadline-fixture-fresh-open) message='Native UI search reply deadline expired; fresh Search returned from opening.' ;;
        search-deadline-fixture-local) message='Native UI search reply deadline expired; fresh Search startup checks completed.' ;;
        search-deadline-fixture-online) message='Native UI search reply deadline expired; local checks completed and the online phase was entered.' ;;
        search-deadline-fixture-narrow) message='Native UI search reply deadline expired; online navigation checks completed and the narrow-layout phase was entered.' ;;
        search-deadline-fixture-stale) message='Native UI search reply deadline expired; narrow-layout checks completed and the stale-response phase was entered.' ;;
        search-deadline-fixture-stale-slow-submit) message='Native UI search reply deadline expired; the first stale-response form submission call returned.' ;;
        search-deadline-fixture-stale-fast-submit) message='Native UI search reply deadline expired; the replacement form submission call returned.' ;;
        search-deadline-fixture-stale-fast-release) message='Native UI search reply deadline expired; the first deferred-response release loop completed.' ;;
        search-deadline-fixture-stale-live-submit) message='Native UI search reply deadline expired; the category-switch form submission call returned.' ;;
        search-deadline-fixture-stale-live-release) message='Native UI search reply deadline expired; the second deferred-response release loop completed.' ;;
        search-deadline-fixture-stale-live-checked) message='Native UI search reply deadline expired; the background-category cache and focus checks completed.' ;;
        search-deadline-fixture-offline) message='Native UI search reply deadline expired; stale-response and cache checks completed and the offline phase was entered.' ;;
        search-deadline-fixture-tabs) message='Native UI search reply deadline expired; offline checks completed and the tab-result phase was entered.' ;;
        search-deadline-fixture-reopen) message='Native UI search reply deadline expired; tab-result checks completed and the Search reopen phase was entered.' ;;
        search-deadline-fixture-reopen-settings) message='Native UI search reply deadline expired; the Settings hook returned during the Search reopen phase.' ;;
        search-deadline-fixture-reopen-focus) message='Native UI search reply deadline expired; the Search address-focus hook returned.' ;;
        search-deadline-fixture-reopen-settled) message='Native UI search reply deadline expired; the Search reopen settle wait returned.' ;;
        search-deadline-fixture-submitted) message='Native UI search reply deadline expired; the final form submission call returned.' ;;
        search-deadline-fixture-complete) message='Native UI search reply deadline expired; successful Search body completion was observed.' ;;
        search-deadline-fixture-cleanup) message='Native UI search reply deadline expired; fixture cleanup entry was observed.' ;;
        search-deadline-fixture-restore) message='Native UI search reply deadline expired; a layout restore attempt was observed, but fixture settlement was not observed.' ;;
        search-deadline-fixture-restored) message='Native UI search reply deadline expired; the persisted layout restore setter completed.' ;;
        search-deadline-fixture-settled) message='Native UI search reply deadline expired; fixture settlement was observed (success or failure).' ;;
        search-deadline-fixture-keyboard) message='Native UI search reply deadline expired; completion of the tab-layout and tab-keyboard checks was observed, but fixture settlement was not observed.' ;;
        search-deadline-fixture-horizontal) message='Native UI search reply deadline expired; horizontal layout setter completion was observed, but fixture settlement was not observed.' ;;
        search-deadline-fixture-vertical) message='Native UI search reply deadline expired; vertical layout setter completion was observed, but fixture settlement was not observed.' ;;
        search-reply-io) message='Native UI search reply file could not be checked, read or removed.' ;;
        search-reply-decode) message='Native UI search reply file could not be decoded.' ;;
        search-reply) message='Native UI search fixture did not yield a decoded reply.' ;;
        search-fixture) message='Native UI search fixture returned an error or failed reply validation.' ;;
        search-layout-keyboard) message='Native UI search fixture layout or keyboard assertion failed.' ;;
        search-local-navigation) message='Native UI search fixture local navigation assertion failed.' ;;
        search-online-navigation) message='Native UI search fixture online navigation assertion failed.' ;;
        search-stale-cache) message='Native UI search fixture stale response or cache assertion failed.' ;;
        search-offline) message='Native UI search fixture offline assertion failed.' ;;
        search-tabs) message='Native UI search fixture tabs assertion failed.' ;;
        player-fixture) message='Native UI player fixture phase failed.' ;;
        driver-capture) message='Native UI driver screenshot capture failed.' ;;
        *) message='Native UI driver failed without a recognized milestone.'; milestone= ;;
      esac
      if [[ "$milestone" == search-deadline-fixture-* ]]; then
        message+="$body$restored${timing:- Settle-timer lag is unknown.}"
      fi
      if [[ "$milestone" == search-deadline-* ]]; then
        message+="$reply"
      fi
      ;;
    system-events) message='System Events key attempt failed.' ;;
    capture) message='Wrapper screenshot capture failed.' ;;
    *) message='Native UI smoke wrapper failed outside a classified stage.' ;;
  esac
  # Diagnostics must not change the exit status or prevent app cleanup.
  (printf '::error title=Native UI smoke::%s\n' "$message") 2>/dev/null || :
}
trap 'annotate_failure "$?"' EXIT

app="${1:?usage: native-ui-smoke.sh /path/to/release/Muninn.app [evidence-dir]}"
evidence="${2:-${NATIVE_UI_EVIDENCE_DIR:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}/muninn-debug-ui-evidence}}"
[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || { echo 'requires hosted Apple Silicon macOS' >&2; exit 2; }
stage=bundle
[[ -d "$app/Contents/MacOS" ]] || { echo "debug app bundle missing: $app" >&2; exit 2; }
stage=wrapper
mkdir -p "$evidence/reports" "$evidence/screenshots" "$evidence/logs"
evidence="$(cd "$evidence" && pwd)"
stage=bundle
app="$(cd "$(dirname "$app")" && pwd)/$(basename "$app")"
# e2e.rs is cfg(debug_assertions)-only. Fail closed if the bridge marker is absent.
exe="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"
binary="$app/Contents/MacOS/$exe"
[[ -x "$binary" ]] || { echo "bundle executable missing: $binary" >&2; exit 2; }
# Use the release bundle only as a metadata/resource template; substitute the debug executable.
debug_binary="${CARGO_TARGET_DIR:-target}/aarch64-apple-darwin/debug/muninn"
[[ -x "$debug_binary" ]] || { echo "debug executable missing: $debug_binary" >&2; exit 2; }
cp "$debug_binary" "$binary"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
if ! python3 -c 'import subprocess,sys; sys.exit(0 if b"native-ui-smoke" in subprocess.check_output(["strings", sys.argv[1]]) else 1)' "$binary"; then
  echo 'bundle executable does not contain the debug native UI smoke marker' >&2
  exit 2
fi
# Keep this run isolated from the developer/runner account's application data.
stage=wrapper
scratch="$(mktemp -d "${TMPDIR:-/tmp}/muninn-native-ui-smoke.XXXXXX")"
export HOME="$scratch/home"
export MUNINN_DATA_DIR="$scratch/data"
mkdir -p "$HOME" "$MUNINN_DATA_DIR"
export MUNINN_E2E_DIR="$scratch/e2e"
export MUNINN_NATIVE_UI_SMOKE=1
# AVFoundation generates the synthetic fixture: bundled FFmpeg builds may omit
# lavfi/testsrc/sine. Keep the pinned bundled FFmpeg solely for decode validation.
stage=media
export NATIVE_SMOKE_MEDIA_FILE="$scratch/native-smoke-30s.mp4"
xcrun swiftc -parse-as-library build/generate-native-fixture.swift -o "$scratch/fixture-generator"
"$scratch/fixture-generator" "$NATIVE_SMOKE_MEDIA_FILE" | tee "$evidence/reports/media-fixture.txt"
[[ -s "$NATIVE_SMOKE_MEDIA_FILE" ]] || { echo 'AVFoundation did not produce native smoke media' >&2; exit 2; }
ffmpeg="$app/Contents/Resources/bin/ffmpeg"
[[ -f "$ffmpeg" && ! -L "$ffmpeg" && -x "$ffmpeg" ]] || { echo "bundled ffmpeg missing/not executable: $ffmpeg" >&2; exit 2; }
if ! "$ffmpeg" -hide_banner -loglevel error -v error -i "$NATIVE_SMOKE_MEDIA_FILE" -map 0:v:0 -f null -; then
  echo 'bundled ffmpeg could not decode AVFoundation native smoke fixture' >&2
  exit 2
fi
# Invoke directly so the controlled environment reaches the app process.
stage=wrapper
"$binary" --native-ui-smoke >"$evidence/logs/open.log" 2>&1 &
app_pid=$!
cleanup() { kill "$app_pid" >/dev/null 2>&1 || true; wait "$app_pid" >/dev/null 2>&1 || true; rm -rf "$scratch"; }
trap 'annotate_failure "$?"; cleanup' EXIT
sleep 5
# The driver's private milestone goes in scratch, not the uploaded evidence.
set +e
MUNINN_NATIVE_UI_STAGE_FILE="$scratch/driver-stage" python3 build/native-ui-driver.py >"$evidence/reports/interactions.txt" 2>&1
interaction_status=$?
set -e
cat "$evidence/reports/interactions.txt"
set +e
osascript -e 'tell application "System Events" to key code 123' >"$evidence/logs/accessibility.stdout.log" 2>"$evidence/logs/accessibility.stderr.log"
key_status=$?
set -e
printf 'System Events key attempt status=%s\n' "$key_status" > "$evidence/reports/os-permission.txt"
printf 'stdout: ' >> "$evidence/reports/os-permission.txt"
cat "$evidence/logs/accessibility.stdout.log" >> "$evidence/reports/os-permission.txt"
printf 'stderr: ' >> "$evidence/reports/os-permission.txt"
cat "$evidence/logs/accessibility.stderr.log" >> "$evidence/reports/os-permission.txt"
set +e
screencapture -x "$evidence/screenshots/window.png" 2>"$evidence/logs/screencapture.stderr.log"
screenshot_status=$?
set -e
printf 'Screenshot status=%s\n' "$screenshot_status" > "$evidence/reports/screenshot.txt"
printf 'Debug bundle: %s\n' "$app" | tee "$evidence/reports/run.txt"
# Select the annotation using the same precedence as the exit status.
if [[ "$interaction_status" != 0 ]]; then stage=driver; exit "$interaction_status"; fi
if [[ "$key_status" != 0 ]]; then stage=system-events; exit "$key_status"; fi
if [[ "$screenshot_status" != 0 ]]; then stage=capture; exit "$screenshot_status"; fi
