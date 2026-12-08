# Actual macOS updater smoke

Opt-in debug-only integration harness. It drives the native app and real registered Muninn updater commands through the existing chrome-webview E2E `eval` bridge (`js` containing `return await Muninn.invoke(...)`); it does not call an invented Tauri plugin command. It tests signed bundle installation/restart and signature-tamper rejection, not a mock updater. Requires Apple Silicon macOS, Rust/Tauri prerequisites, `npx` network access for pinned `@tauri-apps/cli@2.10.1`, and a debug app bundle.

Run from this worktree:

```sh
MUNINN_UPDATER_SMOKE_APP=/absolute/path/Muninn.app build/updater-smoke/run-macos.sh
```

The runner creates a private temporary key, loopback feed, and separate HOME and E2E directories for the two cases. The healthy endpoint paces each chunk before sending it, using `min(archive_bytes / 130, 300000)` bytes/second. This targets 130 seconds; archives over 39 MB take longer at the rate cap. The driver requires more than 120 seconds and allows the planned transfer time plus 60 seconds, bounded by the native 256 MiB archive cap. The server advertises the full length in its only initial `200`, closes halfway through, and accepts only one `Range: bytes=<cut>-` request with the matching `If-Range` ETag. It rejects fresh fallback and extra requests, and records completion only after sending the entire `206` body. The tamper route has no throttling, truncation or resume behavior.

Key generation and signing use the pinned 2.10.1 CLI (`signer generate --ci --write-keys`; `signer sign --private-key-path ...`). No production key/feed is read. The updater public key and endpoint are test overrides.

The backend test hook is a separate implementation dependency: `MUNINN_UPDATER_SMOKE_ENDPOINT`, `MUNINN_UPDATER_SMOKE_PUBKEY`, and `MUNINN_UPDATER_SMOKE_CURRENT_VERSION` must be honored only for debug builds when both `MUNINN_NATIVE_UI_SMOKE=1` and `--native-ui-smoke --updater-smoke` are supplied. The driver intentionally does not supply a Tauri plugin endpoint command; it uses `updater_check`, `updater_status`, `updater_download`, and `updater_install` app APIs. Without the corresponding native hook, the runner must fail rather than report native success.

The runner copies the supplied debug app into isolated healthy and tamper targets. The healthy target must install and relaunch itself; there is no manual relaunch fallback. Post-relaunch evidence requires native process identity from `state({})`: a fresh positive PID and an executable path matching the resolved installed bundle executable. Settings and the unique tab marker are read back after that process is confirmed. The tamper case offers the same newer version with its original signature but altered archive bytes, and must fail with `signature_verification_failed`, keep the old version installed, and still answer the settings API.

The driver captures updater JSONL from the healthy app's Core log at `$HOME/Library/Application Support/<bundle id>/logs/muninn.jsonl` (and its rotated predecessor). The evidence verifier requires the ordered native download stages, including the retry retaining the exact cut, validated `206` (`mode: resumed`), full download, signature verification, and ready state. It also requires install start, re-verification, and install completion requesting restart. The restart itself is proven by native PID/executable identity, not the audit record. Only validated boolean results are copied to `MUNINN_UPDATER_SMOKE_EVIDENCE_DIR`; raw JSONL, server records, identity, status, signatures and keys stay private. Set `MUNINN_UPDATER_SMOKE_KEEP=1` to retain the private workspace for diagnosis.
