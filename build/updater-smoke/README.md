# Actual macOS updater smoke

Opt-in debug-only integration harness. It drives the native app and real registered Muninn updater commands through the existing chrome-webview E2E `eval` bridge (`js` containing `return await Muninn.invoke(...)`); it does not call an invented Tauri plugin command. It tests signed bundle installation/restart and signature-tamper rejection, not a mock updater. Requires Apple Silicon macOS, Rust/Tauri prerequisites, `npx` network access for pinned `@tauri-apps/cli@2.10.1`, and a debug app bundle.

Run from this worktree:

```sh
MUNINN_UPDATER_SMOKE_APP=/absolute/path/Muninn.app build/updater-smoke/run-macos.sh
```

The runner creates a private temporary key, loopback feed, and separate HOME and E2E directories for the two cases. The healthy endpoint paces each chunk before sending it, using `min(archive_bytes / 130, 300000)` bytes/second. This targets 130 seconds; archives over 39 MB take longer at the rate cap. The driver requires more than 120 seconds and allows the planned transfer time plus 60 seconds, bounded by the native 256 MiB archive cap. The server advertises the full length in its only initial `200`, closes halfway through, and accepts only one `Range: bytes=<cut>-` request with the matching `If-Range` ETag. It rejects fresh fallback and extra requests, and records completion only after sending the entire `206` body. The tamper route has no throttling, truncation or resume behavior.

Healthy responses pace two seconds of planned bytes per write, up to 600,000 bytes. Each response starts its own clock at header completion, so best-effort proof work can use part of the first wait but the retry carries no byte credit. Each write, including a short tail, is still bounded by the nominal schedule and the 300,000 B/s budget since the prior flush. At the 256 MiB cap this reduces the total number of paced writes from 1,790 to 448 without changing the Ready budget, retry requirements or minimum duration. Fewer wakeups reduce exposure to accumulated scheduler delay; the prior failure annotations did not measure that delay.

Key generation and signing use the pinned 2.10.1 CLI (`signer generate --ci --write-keys`; `signer sign --private-key-path ...`). No production key/feed is read. The updater public key and endpoint are test overrides.

The backend test hook is a separate implementation dependency: `MUNINN_UPDATER_SMOKE_ENDPOINT`, `MUNINN_UPDATER_SMOKE_PUBKEY`, and `MUNINN_UPDATER_SMOKE_CURRENT_VERSION` must be honored only for debug builds when both `MUNINN_NATIVE_UI_SMOKE=1` and `--native-ui-smoke --updater-smoke` are supplied. The driver intentionally does not supply a Tauri plugin endpoint command; it uses `updater_check`, `updater_status`, `updater_download`, and `updater_install` app APIs. Without the corresponding native hook, the runner must fail rather than report native success.

The runner copies the supplied debug app into isolated healthy and tamper targets. The healthy target must install and relaunch itself; there is no manual relaunch fallback. Post-relaunch evidence requires native process identity from `state({})`: a fresh positive PID and an executable path matching the resolved installed bundle executable. Settings and the unique tab marker are read back after that process is confirmed. The tamper case offers the same newer version with its original signature but altered archive bytes, and must fail with `signature_verification_failed`, keep the old version installed, and still answer the settings API.

Tamper evidence requires one complete, un-ranged response. The private server proof records the byte count and SHA-256 of the bytes successfully written and flushed; the verifier matches them to the full altered fixture and requires a different digest from the signed original. The verifier then reads the tamper app's own isolated HOME log pair after exit. A single started download generation must record `download_completed` with that exact count, then `verification_failed` and terminal `download_failed` with the signature failure reason. Ready or install events, partial logs and mixed generations fail verification. This combines server-side body evidence with native receipt and rejection events; it is not a client-side hash attestation.

The driver captures updater JSONL from the healthy app's Core log at `$HOME/Library/Application Support/<bundle id>/logs/muninn.jsonl` (and its rotated predecessor). The evidence verifier requires the ordered native download stages, including the retry retaining the exact cut, validated `206` (`mode: resumed`), full download, signature verification, and ready state. It also requires install start, re-verification, and install completion requesting restart. The restart itself is proven by native PID/executable identity, not the audit record.

During the existing 120-second exit wait, short bridge probes can report `scheduled_install_rejected` while the original app is live. A missing bridge response is inconclusive, not proof of restart. Transfer failures report the first fixed rejection code from the private server proof (for example `wrong_resume_offset`, `wrong_resume_validator`, `extra_request` or `socket_write_failed`), even if the updater never became ready. Audit order failures identify the first mismatched slot using known stage names, and late assertion failures name the failed boolean checks.

If `MUNINN_UPDATER_SMOKE_EVIDENCE_DIR` is set, its parent must already exist and be trusted, and the destination itself must not exist. The runner stages the three allowlisted boolean JSON files in a private sibling directory and promotes it with an exclusive atomic rename only after both cases pass, the apps and feed have stopped, and workspace cleanup has succeeded. It never replaces a stale or colliding path. The rename makes the directory visible as a unit; it does not guarantee crash durability. CI scopes the destination to the run and attempt, and uploads just these files after updater success; release and UI diagnostics are independent. Raw JSONL, server records (including byte counts and hashes), identity, status, signatures and keys stay private. `MUNINN_UPDATER_SMOKE_KEEP=1` deliberately skips workspace deletion for diagnosis; it does not skip process cleanup or validation.

On failure the outer runner emits one GitHub Actions error annotation titled `Native signed updater smoke`. Its text is a fixed code for the milestone being attempted when the run failed, not a root-cause claim:

| Code | Boundary |
| --- | --- |
| `bundle_setup`, `feed_setup` | Prepare the isolated app copies, then sign, verify and serve the fixtures. |
| `first_authenticated_settings_reply` | Launch and wait for the first valid settings response, in either mode. |
| `identity_discovery` | Check the original app identity, create persistence fixtures and discover the update. |
| `ready_download_transfer_rejected` | The existing one-shot proof read recorded a server rejection. It takes precedence over other download observations; no reason or proof fields enter the annotation. |
| `ready_download_updater_failed` | An updater status reply explicitly reported terminal failure. |
| `ready_download_early`, `ready_download_late` | Ready was observed at or below the minimum, or at or beyond the upper bound, respectively. |
| `ready_download_deadline_no_ready` | The status wait or a download-phase bridge call exhausted the shared deadline without observing Ready, and no usable transfer snapshot refined the label. |
| `ready_download_deadline_no_initial` | The same deadline failure; the snapshot records no accepted initial archive request. |
| `ready_download_deadline_initial_only` | The same deadline failure; the snapshot records the initial request but no accepted resume. It does not show whether the initial response reached the cut. |
| `ready_download_deadline_resume_incomplete` | The snapshot records the accepted resume but neither server completion nor a usable checkpoint. |
| `ready_download_deadline_resume_accepted` | The snapshot records acceptance of the valid resume request. |
| `ready_download_deadline_resume_headers` | The server snapshot records the `206` header send returning, with no usable client audit refinement. It does not show how much of the body was sent. |
| `ready_download_deadline_client_resumed` | The matching client download accepted the resumed `206` response. This does not establish receipt of the body. |
| `ready_download_deadline_client_progress_early`, `ready_download_deadline_client_progress_late` | The latest matching client progress sample was beyond the cut, respectively before or at/after the resumed-body midpoint. A sample does not prove completion. |
| `ready_download_deadline_client_backoff` | A matching attempt-2 failure and retry were observed without a subsequent attempt. This does not show that backoff was still active at the deadline. |
| `ready_download_deadline_client_complete` | The matching client download recorded completion or Ready. This does not establish that the driver saw Ready in time. |
| `ready_download_deadline_resume_flushed` | The server's final resumed-body flush returned, but the snapshot does not yet record authoritative completion. |
| `ready_download_deadline_server_complete` | The same deadline failure; the snapshot records that the server finished sending the resumed body. |
| `ready_download_bridge`, `ready_download` | The eval bridge reported an error, exhausted its own timeout budget, or returned a non-object status reply; the plain code is the fallback when no more specific observation is available. |
| `resume_proof` | Verify the strict resume proof after an in-bounds Ready. |
| `ready_offline_retention` | Keep the same Ready archive through re-check and Offline rejection. |
| `install_exit` | Schedule install and observe the original app exit. |
| `relaunch_response`, `relaunch_identity` | Get fresh bridge replies, then validate the relaunched process identity. |
| `audit_persistence` | Check the native audit, replacement and persisted settings/tab. |
| `tamper`, `receipt` | Prove tamper rejection and continued usability, then validate and exclusively promote the boolean receipt. |
| `healthy_driver`, `cleanup` | Healthy driver failed without a usable marker, or cleanup itself was the only failure. |

The deadline refinements use the existing one-shot transfer-proof read after the deadline, not a record of what was true at the deadline. The server publishes a zero-request snapshot at startup before publishing its feed port; a missing, unreadable or inconsistent proof leaves the generic deadline label, not `ready_download_deadline_no_initial`. Server completion does not prove timely completion, client receipt, signature verification or Ready.

Resume acceptance uses the existing atomic proof write. The `206` header send and the final resumed-body flush each add at most one best-effort write to that same private snapshot. The private headers checkpoint may include a monotonic timestamp; there are no per-chunk writes or heartbeats. A checkpoint may lag the actual transfer if its write fails; it does not count as completion or enter the receipt.

The client refinements run only for the headers checkpoint. Before cleanup, the driver reads bounded complete lines from the isolated log pair without following symlinks at or below the healthy HOME. It requires one started download generation and that generation's validated attempt-2 `resumed` response at the planned cut and total size, not the full success-audit sequence. Only later progress or completion from that same attempt can strengthen the label. A matching retry marker after attempt 2 fails takes precedence over earlier samples; another attempt, progress or completion after that marker, or unusable or ambiguous logs leave the headers label unchanged. Progress is sampled, so no sample beyond the cut is not evidence of a stall. The diagnostic can see events written after the deadline, does not change the failure, and does not capture or export audit data.

The `early` and `late` labels describe byte offsets, not timing. A deadline annotation also reports `client_progress_advanced_near_deadline` when validated counts from existing status polls increased within the final 10 seconds, or `client_progress_unknown` otherwise. Unknown does not imply a stall. Counts and timestamps stay private; the driver makes no extra polls.

When validated client progress reached the latter half of the resumed body, the deadline failure may also report `resume_floor_after_deadline` or `resume_floor_before_deadline`. With a shared monotonic clock (macOS, Python 3.10+) the driver compares the actual deadline to the headers timestamp plus `(size - cut) / rate`, the nominal paced duration of the resumed body. Missing, invalid or equal evidence adds no label. An after-deadline floor means the nominal duration did not fit; a before-deadline floor says nothing about actual transfer completion, verification or Ready. No timestamp enters the receipt or annotation.

After the first successful non-final flush at or beyond the resumed-body midpoint, the server may update the same private headers proof once with the post-flush monotonic time and actual offset. For validated late client progress, `resume_midpoint_cap_after_deadline` means that even at 300,000 bytes/second the remaining bytes could not fit before the original deadline. Missing or invalid evidence, a tie, or an earlier bound adds no midpoint label. This does not identify a cause. No raw proof values enter the receipt or annotation.

Expected Offline and tamper rejection, the intentional transport cut, transient retries and success do not emit annotations. The private milestone marker is not part of the receipt. An annotation requires the wrapper to reach its exit handler; it cannot report a failure before the step starts or after a hard kill.
