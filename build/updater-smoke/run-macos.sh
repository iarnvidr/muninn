#!/usr/bin/env bash
# Real debug Tauri updater integration. Requires hosted Apple Silicon macOS.
set -euo pipefail
milestone=bundle_setup
TMP= SERVER= driver_active= EVIDENCE_DIR= RECEIPT_STAGE= receipt_ready=
stop_feed() {
  local kill_rc=0 wait_rc=0
  [[ -n "$SERVER" ]] || return 0
  kill "$SERVER" 2>/dev/null || kill_rc=$?
  wait "$SERVER" 2>/dev/null || wait_rc=$?
  SERVER=
  # The feed uses the default SIGTERM action. An early exit is not cleanup.
  (( kill_rc == 0 && wait_rc == 143 ))
}
prepare_receipt_destination() {
  local parent=. name="${EVIDENCE_DIR##*/}"
  [[ -n "$name" && "$name" != . && "$name" != .. ]] || return 2
  if [[ "$EVIDENCE_DIR" == */* ]]; then parent="${EVIDENCE_DIR%/*}"; fi
  EVIDENCE_PARENT="$(CDPATH= cd -- "${parent:-/}" 2>/dev/null && pwd -P)" || return 2
  EVIDENCE_DIR="$EVIDENCE_PARENT/$name"
  [[ ! -e "$EVIDENCE_DIR" && ! -L "$EVIDENCE_DIR" ]] || return 2
}
cleanup() {
  local rc=$? child_milestone progress floor midpoint_floor cleanup_rc
  # Accept only fixed enum values from the private driver marker. Never print
  # the marker itself, command output, or anything from the app/feed.
  if (( rc != 0 )) && [[ -n "$driver_active" && -f "$TMP/.failure-milestone" && ! -L "$TMP/.failure-milestone" ]]; then
    # Accept a complete line at EOF, not a prefix ending at NUL or the size cap.
    child_milestone= progress= floor= midpoint_floor=
    if ! IFS= read -r -d '' -n 160 child_milestone 2>/dev/null < "$TMP/.failure-milestone" &&
        [[ "$child_milestone" == *$'\n' ]]; then
      child_milestone="${child_milestone%$'\n'}"
      shopt -u nocasematch
      if [[ "$child_milestone" == ready_download_deadline_client_progress_late\ * ]]; then
        case "${child_milestone#* }" in
          client_progress_*\ resume_floor_before_deadline\ resume_midpoint_cap_after_deadline|\
          client_progress_*\ resume_floor_after_deadline\ resume_midpoint_cap_after_deadline)
            midpoint_floor=' resume_midpoint_cap_after_deadline'
            child_milestone="${child_milestone% *}" ;;
        esac
        case "${child_milestone#* }" in
          client_progress_*\ resume_floor_after_deadline|client_progress_*\ resume_floor_before_deadline)
            floor=" ${child_milestone##* }"
            child_milestone="${child_milestone% *}" ;;
        esac
      fi
      if [[ "$child_milestone" == ready_download_deadline_*\ * ]]; then
        case "${child_milestone#* }" in
          client_progress_advanced_near_deadline|client_progress_unknown)
            progress=" ${child_milestone#* }"
            child_milestone="${child_milestone%% *}" ;;
          *) child_milestone= ;;
        esac
      fi
      case "$child_milestone" in
        bundle_setup|first_authenticated_settings_reply|identity_discovery|ready_download|\
        ready_download_transfer_rejected|ready_download_updater_failed|ready_download_early|ready_download_late|\
        ready_download_deadline_no_ready|ready_download_deadline_no_initial|ready_download_deadline_initial_only|\
        ready_download_deadline_resume_incomplete|ready_download_deadline_resume_accepted|\
        ready_download_deadline_resume_headers|ready_download_deadline_resume_flushed|ready_download_deadline_server_complete|\
        ready_download_deadline_client_resumed|ready_download_deadline_client_progress_early|ready_download_deadline_client_progress_late|ready_download_deadline_client_backoff|ready_download_deadline_client_complete|\
        ready_download_bridge|resume_proof|\
        ready_offline_retention|install_exit|relaunch_response|relaunch_identity|audit_persistence|tamper|cleanup)
          milestone="$child_milestone$progress$floor$midpoint_floor" ;;
      esac
    fi
  fi
  if ! stop_feed && (( rc == 0 )); then
    rc=1
    milestone=cleanup
  fi
  if [[ -n "$TMP" && "${MUNINN_UPDATER_SMOKE_KEEP:-0}" != 1 ]]; then
    rm -rf "$TMP" 2>/dev/null || {
      cleanup_rc=$?
      if (( rc == 0 )); then
        rc=$cleanup_rc
        milestone=cleanup
      fi
    }
  fi
  # The drivers have exited and the feed/workspace cleanup above has succeeded
  # (or KEEP deliberately retained the workspace). Promotion is the last gate.
  if (( rc == 0 )) && [[ -n "$EVIDENCE_DIR" ]]; then
    milestone=receipt
    if [[ -n "$receipt_ready" ]]; then
      python3 "$ROOT/build/updater-smoke/promote_receipt.py" "$RECEIPT_STAGE" "$EVIDENCE_DIR" || rc=$?
    else
      rc=1
    fi
  fi
  if (( rc != 0 )) && [[ -n "$RECEIPT_STAGE" ]]; then
    rm -rf "$RECEIPT_STAGE" 2>/dev/null || :
  fi
  if (( rc == 0 )); then
    (echo 'PASS: native updater smoke; boolean-only evidence generated') 2>/dev/null || :
  fi
  if (( rc != 0 )); then
    (printf '::error title=Native signed updater smoke::%s\n' "$milestone") 2>/dev/null || :
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
: "${MUNINN_UPDATER_SMOKE_APP:?set to built debug Muninn.app}"
[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || { echo 'FAIL: Apple Silicon macOS required' >&2; exit 2; }
[[ -d "$MUNINN_UPDATER_SMOKE_APP/Contents/MacOS" ]] || { echo 'FAIL: expected actual .app bundle' >&2; exit 2; }
TMP="$(mktemp -d "${TMPDIR:-/tmp}/muninn-updater-smoke.XXXXXX")"; chmod 700 "$TMP"
# The final directory must not exist, even if empty or a dangling symlink.
# Never remove or claim a caller's existing destination.
EVIDENCE_DIR="${MUNINN_UPDATER_SMOKE_EVIDENCE_DIR:-}"
if [[ -n "$EVIDENCE_DIR" ]]; then
  milestone=receipt
  prepare_receipt_destination
  milestone=bundle_setup
fi
mkdir -p "$TMP/data" "$TMP/feed" "$TMP/e2e" "$TMP/home" "$TMP/healthy" "$TMP/tampered"
# Preserve real bundle roots and isolate the source app from installer mutation.
ditto "$MUNINN_UPDATER_SMOKE_APP" "$TMP/healthy/Muninn.app"
ditto "$MUNINN_UPDATER_SMOKE_APP" "$TMP/tampered/Muninn.app"
export HOME="$TMP/home" MUNINN_DATA_DIR="$TMP/data" MUNINN_E2E_DIR="$TMP/e2e"
export MUNINN_NATIVE_UI_SMOKE=1
APP="$(cd "$(dirname "$MUNINN_UPDATER_SMOKE_APP")" && pwd)/$(basename "$MUNINN_UPDATER_SMOKE_APP")"
# Use isolated copies, never mutate or launch the caller's source bundle.
OLD="0.2.14-smoke.1"
NEW="0.2.14-smoke.2"
for bundle in "$TMP/healthy/Muninn.app" "$TMP/tampered/Muninn.app"; do
  /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $OLD" "$bundle/Contents/Info.plist"
  codesign --force --deep --sign - "$bundle"
done

milestone=feed_setup
# Isolated ephemeral minisign key; no key material is printed.
npx --yes @tauri-apps/cli@2.10.1 signer generate --ci --write-keys "$TMP/test.key" >"$TMP/keygen.log" 2>&1
PUB="$(find "$TMP" -maxdepth 1 -type f -name '*.key.pub' -print -quit)"
[[ -s "$PUB" ]] || { echo 'FAIL: signer did not produce public key' >&2; exit 2; }
export MUNINN_UPDATER_SMOKE_PUBKEY="$(cat "$PUB")"
# Produce genuine gzip/tar updater payloads rooted at Muninn.app.
make_archive() {
  local version="$1" out="$2" copy="$TMP/Muninn.app"
  rm -rf "$copy"; ditto "$APP" "$copy"
  /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$copy/Contents/Info.plist"
  codesign --force --deep --sign - "$copy"
  mkdir -p "$out"
  tar -czf "$out/Muninn.app.tar.gz" -C "$TMP" Muninn.app
  # CLI emits signature in the requested output file; never scrape stdout.
  npx --yes @tauri-apps/cli@2.10.1 signer sign --private-key-path "$TMP/test.key" --password '' "$out/Muninn.app.tar.gz" >"$TMP/sign.log" 2>&1
  [[ -s "$out/Muninn.app.tar.gz.sig" ]] || { echo 'FAIL: signer did not emit detached .sig file' >&2; exit 2; }
  cp "$out/Muninn.app.tar.gz.sig" "$out/signature"
}
mkdir -p "$TMP/old" "$TMP/new"
make_archive "$OLD" "$TMP/old"
make_archive "$NEW" "$TMP/new"
SIG="$(cat "$TMP/new/Muninn.app.tar.gz.sig")"
OLD_SIG="$(cat "$TMP/old/Muninn.app.tar.gz.sig")"

python3 - "$TMP" "$OLD" "$OLD_SIG" "$NEW" "$SIG" <<'PY'
import json,pathlib,sys
p=pathlib.Path(sys.argv[1]); old,old_sig,version,sig=sys.argv[2:]
(p/'old.json').write_text(json.dumps({'version':old,'signature':old_sig})+'\n')
(p/'new.json').write_text(json.dumps({'version':version,'signature':sig})+'\n')
# Distinct bytes for the fault-free tamper route. Leave the signed original untouched.
archive=p/'feed/Muninn.app.tar.gz'
source=p/'new/Muninn.app.tar.gz'; b=bytearray(source.read_bytes()); b[len(b)//2]^=1; archive.write_bytes(b)
PY
python3 "$ROOT/build/updater-smoke/verify_artifacts.py" "$TMP"
export NO_PROXY="127.0.0.1${NO_PROXY:+,$NO_PROXY}" no_proxy="127.0.0.1${no_proxy:+,$no_proxy}"
python3 "$ROOT/build/updater-smoke/throttle_server.py" "$TMP" 0 >"$TMP/http.log" 2>&1 & SERVER=$!
# Wait for the actual feed endpoint, not an assumed startup delay. Keep the server
# alive throughout polling and fail with a bounded, credential-free diagnostic.
# The raw server log stays in the private workspace, even on readiness failure.
ready=0
for attempt in {1..50}; do
  if ! kill -0 "$SERVER" 2>/dev/null; then
    echo 'FAIL: updater feed server exited before readiness' >&2
    exit 2
  fi
  if [[ -s "$TMP/feed-port.json" ]]; then
    PORT="$(cat "$TMP/feed-port.json")"
    if curl --silent --show-error --fail --max-time 1 \
        "http://127.0.0.1:$PORT/latest.json" -o /dev/null 2>/dev/null; then
      ready=1
      break
    fi
  fi
  sleep 0.1
done
if [[ "$ready" != 1 ]]; then
  echo 'FAIL: updater feed did not become ready at loopback endpoint' >&2
  exit 2
fi
# Desktop Core logs below Tauri's app-data directory in HOME, not MUNINN_DATA_DIR.
export MUNINN_UPDATER_SMOKE_ENDPOINT="http://127.0.0.1:$PORT/manifest"
# Fallback if the driver cannot start or cannot leave a private marker.
milestone=healthy_driver
driver_active=1
python3 "$ROOT/build/updater-smoke/driver.py" healthy "$TMP" "$TMP/healthy/Muninn.app"
driver_active=
milestone=tamper
mkdir -p "$TMP/tamper-home" "$TMP/tamper-e2e" "$TMP/tamper-data"
export HOME="$TMP/tamper-home" MUNINN_E2E_DIR="$TMP/tamper-e2e" MUNINN_DATA_DIR="$TMP/tamper-data"
export MUNINN_UPDATER_SMOKE_ENDPOINT="http://127.0.0.1:$PORT/tampered/latest.json"
driver_active=1
python3 "$ROOT/build/updater-smoke/driver.py" tampered "$TMP" "$TMP/tampered/Muninn.app"
driver_active=
# Finalize the private proof after the serial server's archive handler returns
# and the app has exited, before stopping and reaping the feed.
curl -q --silent --fail --max-time 2 "http://127.0.0.1:$PORT/tampered/finalize" -o /dev/null
milestone=cleanup
stop_feed
milestone=receipt
if [[ -n "$EVIDENCE_DIR" ]]; then
  # A private sibling guarantees the same filesystem even if TMPDIR differs.
  RECEIPT_STAGE="$(umask 077; mktemp -d "$EVIDENCE_PARENT/.muninn-updater-receipt.XXXXXX" 2>/dev/null)"
  (umask 077; python3 "$ROOT/build/updater-smoke/verify_evidence.py" "$TMP" "$RECEIPT_STAGE")
  receipt_ready=1
else
  (umask 077; python3 "$ROOT/build/updater-smoke/verify_evidence.py" "$TMP")
fi
