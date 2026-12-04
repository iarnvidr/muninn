# Diagnosing stalls on cached MP4 playback

## What the samples establish—and what they do not

A complete cached MP4 is reported as `kind=file` at `/media/<exact-entry>` and is attached directly by the UI. Only MKV and WebM proactively enter compatibility preparation (`core/src/watch.rs:153–168,223–238`). The UI may request compatibility fallback for media-element error code 3 or 4; `stalled` is only logged (`ui/watch.js:615–628,641–659,765–781`). The completed-file ffmpeg path in `core/src/local_playback.rs:200–205,238–261` is separate. Therefore `local_compatibility=false` rules out a compatibility-window stall for these samples.

The known AV1/WebM and native HLS issues (`docs/KNOWN_ISSUES.md:7–14`) and the offset-window contract (`docs/LOCAL_PLAYBACK_WINDOW.md:13–56,66–72`) do not explain a direct MP4 stall.

Treat the 512 telemetry records as event samples, not 512 unique failures: `ui/watch.js:641–659` throttles each event type to once per second. A positive `decoded_frames` count means the element processed frames at some point; it does not show that frames continued advancing or were displayed. Aggregate counts alone do not identify a cause.

Compare consecutive samples for the same entry and source: time and frame-count deltas; `ready_state` and `network_state`; buffered versus seekable ranges; paused/seeking state; and `resume_pending`/`resume_done`. Stationary time at a buffer edge with low readiness points toward data delivery. Stationary time inside a buffered interval while neither paused nor seeking points toward container/sample, decode, or presentation behavior. Repeated seeks or resume transitions suggest a player lifecycle issue. These are discriminators, not findings established by the aggregate count.

## Correlating media delivery

Correlate `media.served` events by exact entry and request time, examining method, `Range`, status, and length (`crates/server/src/lib.rs:657–663`). These are response headers, not proof that the response body finished. The PWA adapter requires authentication and a complete exact entry before forwarding the request (`crates/server/src/web/mod.rs:288–336`). Growing semantics are enabled only for incomplete entries (`core/src/jobs.rs:445–456`); for complete files the range handler uses on-disk length and does not wait on a writer for an immutable complete copy (`crates/media/src/range.rs:127–149,177–191,220–255`).

Compare full, suffix, and seek responses and verify actual bytes before diagnosing a range bug. If delivery is sound, compare the affected file's timestamps and playback in a native player on the same Mac. Without a reproduction, make no production change: do not trigger HLS on `stalled` or adjust range timers.

## Reproduction

`cached_mp4_tail_ranges_and_partially_grown_file_headers` in `crates/media/src/range.rs` exercises the real range handler with a local cached-file fixture. Open-ended and suffix requests near EOF return matching 206, `Content-Range`, `Content-Length`, and `Accept-Ranges` for a complete file, whether metadata is placed at the front or end: those responses alone should not stall a browser. For a growing file with final size 1200 and only 1000 bytes present, `bytes=1100-` is nevertheless advertised as `206 bytes 1100-1199/1200`, length 100, bytes accepted; a browser may wait/stall until the writer supplies those bytes. The test only records current behavior and does not change range handling.

`crates/media/tests/mp4_range_replay.rs` adds a Rust-only HTTP/1.1 loopback replay through the real range handler. Its explicitly synthetic browser-shaped table uses an initial probe, an open-ended fetch closed after a partial body, a tail fetch, and a backward seek; it is not asserted to be the exact failing browser sequence. Passing establishes byte delivery and clean follow-up requests for this isolated sequence only, not playback or the affected Mac's adapter, network, or decoder behavior.

To capture an owner trace on the affected Mac, use browser developer-tools Network logging (or an equivalent local request logger) and preserve the ordered request method, exact `Range` header value, and whether each response body was drained or its request cancelled/connection closed. Redact URLs, paths, cookies, authorization headers, and credentials before sharing; these are not needed for this replay. Substitute the trace for the synthetic table only when an owner capture is available.
