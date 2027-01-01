//! Local compatibility playback. Originals stay untouched; ffmpeg writes a
//! temporary HLS stream (fragmented MP4), with no YouTube requests or downloads.
//!
//! # Timeline contract
//!
//! The HLS output is **window relative**: media time 0 of the playlist is the
//! original (source) time `offset_seconds`. A window is prepared by seeking the
//! input (`-ss` before `-i`, frame accurate) to `offset_seconds` and encoding to
//! the end of the source, so a resume at 353 s encodes from about 348 s, never
//! from 0 s. Every status therefore carries:
//!
//! * `offset_seconds`: original time of playlist time 0 (the window start);
//! * `prepared_seconds`: window-relative length of the segments written so far;
//! * `prepared_until`: `offset_seconds + prepared_seconds`, original time;
//! * `duration_seconds`: duration of the whole *original* (entry metadata or
//!   `ffmpeg -i`), never the window length;
//! * `target_seconds`: the position the caller asked for; `ready` turns true
//!   once `prepared_until` is a little past it (or the window is complete);
//! * `job_id` / `generation`: identity of the ffmpeg job and of the latest
//!   viewing session that asked for it, so a stale stop cannot end a newer one.
//!
//! Original time = `offset_seconds + video.currentTime`. A seek outside
//! `[offset_seconds, prepared_until]` is answered by preparing a new window near
//! the new target (one ffmpeg job at a time, the previous one is cancelled).
//!
//! Sources whose streams are already H.264 (8-bit 4:2:0) with AAC or no audio are
//! remuxed with `-c copy` (cheap, I/O bound) from time 0; everything else is
//! encoded (VideoToolbox on macOS, x264 on development hosts).
use crate::{Core, Error, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

/// Target HLS segment length, and the keyframe interval of encoded output.
pub const SEGMENT_SECONDS: f64 = 3.0;
/// How far before the requested position an encoded window starts.
const START_LEAD_SECONDS: f64 = 3.0;
/// `ready` once the prepared window reaches this far past the target.
const READY_MARGIN_SECONDS: f64 = 1.0;
/// A running encode is reused for a target this far beyond what it has written.
const REUSE_AHEAD_SECONDS: f64 = 12.0;
/// Finished windows kept for reopening (including the current one).
const MAX_RETAINED_OUTPUTS: usize = 2;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Re-encode to H.264/AAC from a window start near the target.
    Encode,
    /// `-c copy` into fMP4 HLS (source is already H.264 + AAC).
    Remux,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Encode => "encode",
            Mode::Remux => "remux",
        }
    }
}

/// What `ffmpeg -i` reports about a source.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaProbe {
    pub duration: Option<f64>,
    pub video: Option<String>,
    /// First video stream is 8-bit 4:2:0.
    pub video_420_8bit: bool,
    pub audio: Option<String>,
}

impl MediaProbe {
    pub fn mode(&self) -> Mode {
        let video_ok = self.video.as_deref() == Some("h264") && self.video_420_8bit;
        let audio_ok = self.audio.as_deref().map_or(true, |a| a == "aac");
        if video_ok && audio_ok {
            Mode::Remux
        } else {
            Mode::Encode
        }
    }
}

pub struct LocalPlayback {
    id: u64,
    generation: AtomicU64,
    entry_id: String,
    dir_name: String,
    dir: PathBuf,
    offset: f64,
    mode: Mode,
    duration: Option<f64>,
    probe: MediaProbe,
    target: Mutex<f64>,
    cancel: AtomicBool,
    done: AtomicBool,
    error: Mutex<Option<String>>,
}

/// All prepared windows and running jobs, oldest first.
#[derive(Default)]
pub struct LocalPlaybacks {
    jobs: Vec<Arc<LocalPlayback>>,
    next_job: u64,
    next_generation: u64,
    /// Newest desktop Watch or prepare sequence seen for each client token.
    last_request: std::collections::HashMap<String, u64>,
}

impl LocalPlaybacks {
    fn check_request(&self, request: Option<(&str, u64)>) -> Result<()> {
        let Some((client, seq)) = request else {
            return Ok(());
        };
        let latest = self.last_request.get(client);
        if latest.is_some_and(|last| seq < *last) {
            return Err(Error::bad("superseded by a newer playback request"));
        }
        Ok(())
    }
}

/// Window progress derived from an HLS playlist.
#[derive(Debug, PartialEq)]
pub struct WindowState {
    pub segments: usize,
    pub prepared_seconds: f64,
    pub finished: bool,
    pub ready: bool,
}

pub fn window_state(playlist: &str, offset: f64, target: f64) -> WindowState {
    let segments = playlist
        .lines()
        .filter(|line| line.ends_with(".m4s"))
        .count();
    let finished = playlist.contains("#EXT-X-ENDLIST");
    let prepared_seconds = playlist
        .lines()
        .filter_map(|line| {
            line.strip_prefix("#EXTINF:")?
                .split(',')
                .next()?
                .parse::<f64>()
                .ok()
        })
        .sum::<f64>();
    let ready =
        segments > 0 && (finished || offset + prepared_seconds >= target + READY_MARGIN_SECONDS);
    WindowState {
        segments,
        prepared_seconds,
        finished,
        ready,
    }
}

/// Window start for a target: a segment boundary a little before it. Remux
/// always starts at 0 because stream copy can only cut on source keyframes,
/// which would make the window start inexact.
pub fn window_start(target: f64, mode: Mode) -> f64 {
    if mode == Mode::Remux || !(target > START_LEAD_SECONDS) {
        return 0.0;
    }
    ((target - START_LEAD_SECONDS) / SEGMENT_SECONDS).floor() * SEGMENT_SECONDS
}

/// Same rule as the UI: resume only past 5 s and not within 10 s of the end.
pub fn resume_position(position: f64, duration: Option<f64>) -> f64 {
    if !(position > 5.0) {
        return 0.0;
    }
    if duration.is_some_and(|d| d > 0.0 && position >= d - 10.0) {
        return 0.0;
    }
    position
}

fn local_manifest(dir: &std::path::Path, web: bool) -> std::io::Result<String> {
    if web {
        crate::stream::read_hls_manifest(dir)
    } else {
        std::fs::read_to_string(dir.join("index.m3u8"))
    }
}

impl LocalPlayback {
    fn alive(&self) -> bool {
        !self.cancel.load(Ordering::SeqCst) && self.error.lock().unwrap().is_none()
    }
    /// Can this window serve `target` without starting a new job?
    fn covers(&self, target: f64, web: bool) -> bool {
        if !self.alive() || target + 0.001 < self.offset {
            return false;
        }
        let Ok(playlist) = local_manifest(&self.dir, web) else {
            // Nothing written yet: a running job is reusable if the target is near its start.
            return !self.done.load(Ordering::SeqCst)
                && (self.mode == Mode::Remux || target <= self.offset + REUSE_AHEAD_SECONDS);
        };
        let state = window_state(&playlist, self.offset, target);
        if state.finished {
            return true;
        }
        if self.done.load(Ordering::SeqCst) {
            return false;
        }
        self.mode == Mode::Remux
            || target <= self.offset + state.prepared_seconds + REUSE_AHEAD_SECONDS
    }
}

impl Core {
    /// Record the intent even if it does not need the compatibility gate.
    /// An equal sequence is an allowed retry (or Watch delegating to prepare).
    pub(crate) fn admit_playback_request(&self, request: Option<(&str, u64)>) -> Result<()> {
        if let Some((client, seq)) = request {
            let mut set = self
                .local_playbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set.check_request(request)?;
            set.last_request.insert(client.to_owned(), seq);
        }
        Ok(())
    }

    pub(crate) fn check_playback_request(&self, request: Option<(&str, u64)>) -> Result<()> {
        if request.is_none() {
            return Ok(());
        }
        self.local_playbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .check_request(request)
    }

    /// Prepares local playback from the saved resume position of the video.
    pub fn prepare_local_playback(self: &Arc<Self>, id: &str) -> Result<Value> {
        self.prepare_local_playback_at(id, None)
    }

    /// Prepares (or reuses) a window near `position` (original time, seconds).
    /// `None` means the saved resume position. Returns the status.
    pub fn prepare_local_playback_at(
        self: &Arc<Self>,
        id: &str,
        position: Option<f64>,
    ) -> Result<Value> {
        self.prepare_local_playback_for(id, position, None)
    }

    /// Like `prepare_local_playback_at`, for a UI session that numbers its requests
    /// (`client` = a token of the page, `seq` = its monotonic counter). Requests may be
    /// handled out of order across entries. Checks at each compatibility state change
    /// keep work already superseded by a newer request from mutating a window.
    pub fn prepare_local_playback_for(
        self: &Arc<Self>,
        id: &str,
        position: Option<f64>,
        request: Option<(&str, u64)>,
    ) -> Result<Value> {
        self.prepare_local_playback_inner(id, position, request, false)
    }

    pub(crate) fn prepare_local_playback_for_web(self: &Arc<Self>, id: &str) -> Result<Value> {
        self.prepare_local_playback_inner(id, None, None, true)
    }

    fn prepare_local_playback_inner(
        self: &Arc<Self>,
        id: &str,
        position: Option<f64>,
        request: Option<(&str, u64)>,
        web: bool,
    ) -> Result<Value> {
        self.prepare_local_playback_with(
            id,
            position,
            request,
            web,
            probe_local_source,
            Self::wait_local_playback,
        )
    }

    fn prepare_local_playback_with(
        self: &Arc<Self>,
        id: &str,
        position: Option<f64>,
        request: Option<(&str, u64)>,
        web: bool,
        probe_source: impl FnOnce(&str, &str, bool) -> MediaProbe,
        mut wait_for_stop: impl FnMut(&LocalPlayback) -> Result<()>,
    ) -> Result<Value> {
        let entry = self.resolve_media_entry(id)?;
        if !entry.is_complete() {
            return Err(Error::bad("finish importing this copy first"));
        }
        let source = entry
            .file_path
            .clone()
            .ok_or_else(|| Error::bad("copy has no local file"))?;
        let ffmpeg =
            self.tools().ffmpeg.path.ok_or_else(|| {
                Error::other("ffmpeg is not ready for local compatibility playback")
            })?;
        // A valid prepare supersedes older requests even while waiting for the gate.
        self.admit_playback_request(request)?;
        // The gate serializes preparations, not intent admission. Do not hold
        // the state mutex across probe or stop wait. Web callers still retry if busy.
        let _gate = if web {
            match self.local_playback_gate.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(Error::Conflict("playback preparation is busy".into()))
                }
            }
        } else {
            self.local_playback_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let known_duration = entry.duration_seconds.map(f64::from).filter(|d| *d > 0.0);
        let requested = match position {
            Some(p) => p,
            None => resume_position(
                self.content
                    .get_progress(&entry.video_id)
                    .ok()
                    .flatten()
                    .map_or(0.0, |p| p.position_seconds),
                known_duration,
            ),
        };
        let mut target = if requested.is_finite() && requested > 0.0 {
            requested
        } else {
            0.0
        };
        if let Some(d) = known_duration {
            target = target.min((d - 1.0).max(0.0));
        }

        let mut set = self
            .local_playbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Recheck after the gate, under the same mutex as adoption and its cancels.
        set.check_request(request)?;
        set.jobs
            .retain(|job| !(job.done.load(Ordering::SeqCst) && !job.alive()));
        let reusable = set
            .jobs
            .iter()
            .filter(|job| job.entry_id == id && job.covers(target, web))
            .max_by_key(|job| job.generation.load(Ordering::SeqCst))
            .cloned();
        if let Some(job) = reusable {
            self.adopt(&mut set, &job, target);
            self.evict_outputs(&mut set, &job);
            return Ok(self.job_status(&job, web));
        }
        let probe = set
            .jobs
            .iter()
            .find(|job| job.entry_id == id)
            .map(|job| job.probe.clone());
        drop(set);
        let probe = probe.unwrap_or_else(|| probe_source(&ffmpeg, &source, web));
        let mode = probe.mode();
        if mode == Mode::Encode {
            self.check_playback_request(request)?;
            ensure_encoder(&ffmpeg, PLATFORM_ENCODER)?;
        }
        let duration = probe.duration.or(known_duration);
        if let Some(d) = duration {
            target = target.min((d - 1.0).max(0.0));
        }
        let offset = window_start(target, mode);

        // Only one ffmpeg at a time: cancel whatever runs and wait until it is gone.
        let stopping: Vec<_> = {
            let set = self
                .local_playbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set.check_request(request)?;
            set.jobs
                .iter()
                .filter(|job| !job.done.load(Ordering::SeqCst))
                .map(|job| {
                    job.cancel.store(true, Ordering::SeqCst);
                    Arc::clone(job)
                })
                .collect()
        };
        for job in &stopping {
            wait_for_stop(job)?;
        }

        let mut set = self
            .local_playbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // A newer intent may have arrived while the old worker was stopping.
        set.check_request(request)?;
        set.next_job += 1;
        set.next_generation += 1;
        let job_id = set.next_job;
        let dir_name = format!("{id}.local.{job_id}");
        let dir = self.paths.cache_dir.join("hls").join(&dir_name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let job = Arc::new(LocalPlayback {
            id: job_id,
            generation: AtomicU64::new(set.next_generation),
            entry_id: id.to_string(),
            dir_name,
            dir,
            offset,
            mode,
            duration,
            probe,
            target: Mutex::new(target),
            cancel: AtomicBool::new(false),
            done: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        set.jobs.push(job.clone());
        self.evict_outputs(&mut set, &job);
        // Register and dispatch together, before another intent can be admitted.
        let core = self.clone();
        let entry_id = id.to_string();
        let thread_job = job.clone();
        let spawned = std::thread::Builder::new().name("muninn-local-playback".into()).spawn(move || {
            let result = core.run_local_playback(&ffmpeg, &source, &thread_job);
            if let Err(error) = &result {
                *thread_job.error.lock().unwrap() = Some(error.to_string());
            }
            // Partial output of a failed or cancelled job is useless; free it before
            // announcing that the worker is gone. A job that finished despite a cancel
            // request (it was already writing the end of the playlist) is a complete
            // window: keep it for reopening.
            if result.is_ok() {
                thread_job.cancel.store(false, Ordering::SeqCst);
            } else {
                let _ = std::fs::remove_dir_all(&thread_job.dir);
            }
            thread_job.done.store(true, Ordering::SeqCst);
            if result.is_ok() {
                let mut set = core.local_playbacks.lock().unwrap_or_else(|e| e.into_inner());
                core.evict_outputs(&mut set, &thread_job);
            }
            core.log_event(
                if result.is_ok() { "info" } else { "error" },
                "playback.local",
                json!({"entry_id":entry_id,"job_id":thread_job.id,"mode":thread_job.mode.name(),"offset_seconds":thread_job.offset,
                    "success":result.is_ok(),"error":result.err().map(|e|e.to_string())}),
            );
        });
        if let Err(error) = spawned {
            *job.error.lock().unwrap() = Some(error.to_string());
            job.done.store(true, Ordering::SeqCst);
            return Err(error.into());
        }
        drop(set);
        self.log_event(
            "info",
            "playback.local.prepare",
            json!({"entry_id":id,"job_id":job.id,"mode":mode.name(),"offset_seconds":offset,"target_seconds":target}),
        );
        Ok(self.job_status(&job, web))
    }

    /// Makes `job` the current session for its entry: bumps its generation, records
    /// the new target and cancels every other running job (one ffmpeg at a time).
    fn adopt(&self, set: &mut LocalPlaybacks, job: &Arc<LocalPlayback>, target: f64) {
        set.next_generation += 1;
        job.generation.store(set.next_generation, Ordering::SeqCst);
        *job.target.lock().unwrap() = target;
        for other in &set.jobs {
            if !Arc::ptr_eq(other, job) && !other.done.load(Ordering::SeqCst) {
                other.cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Keeps finished windows bounded: at most `MAX_RETAINED_OUTPUTS` of them and
    /// no more than a quarter of the cache budget, newest first. Never `keep`.
    fn evict_outputs(&self, set: &mut LocalPlaybacks, keep: &Arc<LocalPlayback>) {
        let budget = self.video.settings().max_disk_bytes / 4;
        let mut finished: Vec<_> = set
            .jobs
            .iter()
            .filter(|job| job.done.load(Ordering::SeqCst) && job.alive())
            .cloned()
            .collect();
        finished.sort_by_key(|job| std::cmp::Reverse(job.generation.load(Ordering::SeqCst)));
        // A running `keep` will become a retained window, so it already holds a slot.
        let (mut count, mut bytes) = (usize::from(!keep.done.load(Ordering::SeqCst)), 0u64);
        let mut evicted = Vec::new();
        for job in finished {
            let size = dir_size(&job.dir);
            if Arc::ptr_eq(&job, keep) || (count < MAX_RETAINED_OUTPUTS && bytes + size <= budget) {
                count += 1;
                bytes += size;
            } else {
                let _ = std::fs::remove_dir_all(&job.dir);
                evicted.push(job.id);
            }
        }
        set.jobs.retain(|job| !evicted.contains(&job.id));
    }

    /// Status of the current window of an entry; `None` when nothing is prepared
    /// or the latest session was stopped.
    pub fn local_playback_status(&self, id: &str) -> Option<Value> {
        self.local_playback_status_inner(id, false)
    }

    pub(crate) fn local_playback_status_for_web(&self, id: &str) -> Option<Value> {
        self.local_playback_status_inner(id, true)
    }

    fn local_playback_status_inner(&self, id: &str, web: bool) -> Option<Value> {
        let job = {
            let set = self
                .local_playbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // Cancellation belongs to the previous viewing session. Never offer its
            // unfinished playlist (or its eventual "stopped" error) to a later one.
            set.jobs
                .iter()
                .filter(|job| job.entry_id == id && !job.cancel.load(Ordering::SeqCst))
                .max_by_key(|job| job.generation.load(Ordering::SeqCst))
                .cloned()?
        };
        Some(self.job_status(&job, web))
    }

    /// Resolve a registered window by video and job without opening its manifest.
    pub fn local_playback_directory(&self, video_id: &str, job_id: u64) -> Option<String> {
        let set = self
            .local_playbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set.jobs
            .iter()
            .find(|job| {
                job.id == job_id
                    && job.alive()
                    && crate::videodb::split_entry_id(&job.entry_id)
                        .is_some_and(|(video, variant)| video == video_id && variant.is_some())
            })
            .map(|job| job.dir_name.clone())
    }

    fn job_status(&self, job: &LocalPlayback, web: bool) -> Value {
        let error = job.error.lock().unwrap().clone();
        let target = *job.target.lock().unwrap();
        let playlist = local_manifest(&job.dir, web).unwrap_or_default();
        let state = window_state(&playlist, job.offset, target);
        let prepared_until = job.offset + state.prepared_seconds;
        // ffmpeg writes ENDLIST before exiting. Keep ready segments playable,
        // but only advertise a reusable window once the worker committed it.
        let complete = state.finished && job.done.load(Ordering::SeqCst) && job.alive();
        json!({"state":if error.is_some(){"error"}else if complete{"cached"}else if state.segments>0{"streaming"}else{"resolving"},
            "kind":"hls","local":true,"entry_id":job.entry_id,"ready":error.is_none()&&state.ready,
            "progress":if complete{1.0}else{0.0},"prepared_seconds":state.prepared_seconds,"error":error,
            "mode":job.mode.name(),"job_id":job.id,"generation":job.generation.load(Ordering::SeqCst),
            "offset_seconds":job.offset,"prepared_until":prepared_until,"window_complete":complete,
            "target_seconds":target,"duration_seconds":job.duration,
            "url_path":format!("/h/{}/{}/index.m3u8",self.token(),job.dir_name)})
    }

    fn wait_local_playback(job: &LocalPlayback) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !job.done.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return Err(Error::Conflict("local playback is still stopping".into()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// Stops every running job of the entry. Finished windows stay for reopening.
    pub fn stop_local_playback(&self, id: &str) -> Result<()> {
        self.stop_local_playback_generation(id, None)
    }

    /// Stops the running job of the entry only if its latest session is
    /// `generation`. A stop from an older session (the job was reused or replaced
    /// since) is a no-op, so a late callback cannot end the current session.
    pub fn stop_local_playback_generation(&self, id: &str, generation: Option<u64>) -> Result<()> {
        let running: Vec<_> = {
            let set = self
                .local_playbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            set.jobs
                .iter()
                .filter(|job| job.entry_id == id && !job.done.load(Ordering::SeqCst))
                .filter(|job| {
                    generation.map_or(true, |g| job.generation.load(Ordering::SeqCst) == g)
                })
                .map(|job| {
                    job.cancel.store(true, Ordering::SeqCst);
                    Arc::clone(job)
                })
                .collect()
        };
        for job in &running {
            Self::wait_local_playback(job)?;
        }
        Ok(())
    }

    fn run_local_playback(&self, ffmpeg: &str, source: &str, job: &LocalPlayback) -> Result<()> {
        let mut child = Command::new(ffmpeg)
            .args(local_playback_args(
                source,
                &job.dir,
                PLATFORM_ENCODER,
                job.offset,
                job.mode,
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stderr = child.stderr.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.by_ref().take(65536).read_to_end(&mut bytes);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            String::from_utf8_lossy(&bytes).into_owned()
        });
        let settings = self.video.settings();
        let mut stopped = None;
        let result = (|| -> Result<std::process::ExitStatus> {
            loop {
                if let Some(status) = child.try_wait()? {
                    break Ok(status);
                }
                if self.shutdown.load(Ordering::SeqCst) || job.cancel.load(Ordering::SeqCst) {
                    stopped = Some("local playback stopped");
                } else if crate::util::free_space(&self.paths.data_dir)
                    .is_some_and(|n| n < settings.min_free_bytes)
                {
                    stopped = Some("not enough free disk space for compatible playback");
                } else if dir_size(&job.dir) > settings.max_disk_bytes / 4 {
                    stopped = Some("compatible playback reached its temporary disk limit");
                }
                if stopped.is_some() {
                    let _ = child.kill();
                    break Ok(child.wait()?);
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let stderr = reader.join().unwrap_or_default();
        let status = result?;
        if let Some(message) = stopped {
            return Err(Error::other(message));
        }
        if !status.success() {
            return Err(Error::other(explain_conversion_failure(&stderr)));
        }
        Ok(())
    }
}

fn dir_size(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok()?.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

fn probe_local_source(ffmpeg: &str, source: &str, web: bool) -> MediaProbe {
    if !web {
        return probe_media(ffmpeg, source);
    }
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-i", source]);
    run_web_probe(&mut cmd, PROBE_TIMEOUT)
        .map(|(output, _)| parse_probe(&output))
        .unwrap_or_default()
}

/// Runs `ffmpeg -i source` (no output, so it only prints stream information) and
/// parses the result. Failure or timeout yields an empty probe, which means
/// "encode, duration unknown".
fn probe_media(ffmpeg: &str, source: &str) -> MediaProbe {
    let Ok(mut child) = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-i", source])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return MediaProbe::default();
    };
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.by_ref().take(65536).read_to_end(&mut bytes);
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < PROBE_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    parse_probe(&reader.join().unwrap_or_default())
}

const CACHED_INPUT_OPTIONS: &[&str] = &[
    "-xerror",
    "-abort_on",
    "empty_output_stream",
    "-protocol_whitelist",
    "file",
    "-format_whitelist",
    "mov,matroska,webm,mp3,ogg,wav,aac,flac",
];

/// Web-only cached-media header, obtained while testing the opening.
/// Neither the declared duration nor a successful opening decode verifies the tail.
#[derive(Clone, Copy)]
pub struct CachedMedia {
    pub duration: f64,
    pub has_video: bool,
}

pub fn probe_cached_media(ffmpeg: &str, source: &str) -> Option<CachedMedia> {
    let (probe, _) = decode_cached_sample(
        ffmpeg,
        source,
        0.0,
        "1",
        &["-map", "0:V:0?", "-map", "0:a:0?"],
    )?;
    Some(CachedMedia {
        duration: probe.duration?,
        has_video: probe.video.is_some(),
    })
}

impl CachedMedia {
    /// Seek accurately and decode a small window around the reported position.
    /// Read progress from the video alone (or audio alone for audio-only files),
    /// so a longer audio track cannot extend the verified video timeline.
    pub fn probe_extent(self, ffmpeg: &str, source: &str, target: f64) -> Option<f64> {
        if !target.is_finite() || target < 0.0 {
            return None;
        }
        let start = (target - 0.5).max(0.0);
        let track: &[&str] = if self.has_video {
            // Do not synthesize frames or round PTS to a constant frame rate.
            &[
                "-map",
                "0:V:0",
                "-fps_mode:v",
                "passthrough",
                "-enc_time_base:v",
                "-1",
            ]
        } else {
            &["-map", "0:a:0"]
        };
        let (_, decoded) = decode_cached_sample(ffmpeg, source, start, "0.75", track)?;
        Some(start + decoded.min(0.75))
    }
}

/// A successful mux may still have ended one track at an upstream disconnect.
/// Decode both ends with every requested stream mapped explicitly. FFmpeg's
/// empty_output_stream check then fails if even one has no packets at the tail.
#[cfg(unix)]
pub(crate) fn verify_stream_output(
    ffmpeg: &str,
    source: &str,
    expected: Option<f64>,
    video: bool,
    audio: bool,
) -> bool {
    let mut tracks = Vec::new();
    if video {
        tracks.extend(["-map", "0:V:0", "-fps_mode:v", "passthrough"]);
    }
    if audio {
        tracks.extend(["-map", "0:a:0"]);
    }
    let Some((probe, _)) = decode_cached_sample(ffmpeg, source, 0.0, "1", &tracks) else {
        return false;
    };
    let Some(duration) = probe.duration.filter(|d| d.is_finite() && *d > 0.0) else {
        return false;
    };
    // Provider metadata is often rounded up to whole seconds.
    if expected.is_some_and(|d| d > duration + 2.0) {
        return false;
    }
    duration <= 1.0
        || decode_cached_sample(ffmpeg, source, (duration - 1.5).max(0.0), "1.5", &tracks).is_some()
}

fn decode_cached_sample(
    ffmpeg: &str,
    source: &str,
    start: f64,
    length: &str,
    tracks: &[&str],
) -> Option<(MediaProbe, f64)> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "info",
        "-nostats",
        "-progress",
        "pipe:2",
    ])
    .args(CACHED_INPUT_OPTIONS)
    .args(["-threads", "2", "-ss", &format!("{start:.6}"), "-i", source])
    .args(tracks)
    .args(["-t", length, "-f", "null", "-"]);
    let (output, success) = run_web_probe(&mut cmd, PROBE_TIMEOUT)?;
    // FFmpeg 9 rejects the legacy -1 spelling. Only retry this specific
    // option error, never a corrupt file, timeout or failed decode.
    if !success
        && tracks.ends_with(&["-enc_time_base:v", "-1"])
        && output.contains("Invalid time base: -1")
    {
        let mut modern = tracks.to_vec();
        *modern.last_mut()? = "demux";
        return decode_cached_sample(ffmpeg, source, start, length, &modern);
    }
    if !success {
        return None;
    }
    let probe = parse_probe(&output);
    if probe.video.is_none() && probe.audio.is_none() {
        return None;
    }
    let micros = output
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("out_time_us=")?.parse::<u64>().ok())?;
    (micros > 0).then_some((probe, micros as f64 / 1_000_000.0))
}

#[cfg(unix)]
fn run_web_probe(cmd: &mut Command, timeout: Duration) -> Option<(String, bool)> {
    use std::io::ErrorKind;
    use std::os::{fd::AsRawFd, unix::process::CommandExt};

    let deadline = Instant::now() + timeout;
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stderr = child.stderr.take().expect("piped stderr");
    let fd = stderr.as_raw_fd();
    // Only the read end is nonblocking. No background reader can get stuck
    // if a wrapper exits while a descendant keeps its write end open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    let result =
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            None
        } else {
            let mut bytes = Vec::new();
            let mut buf = [0; 8192];
            let mut eof = false;
            let mut status = None;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break None;
                }
                if !eof {
                    match stderr.read(&mut buf) {
                        Ok(0) => eof = true,
                        Ok(n) => {
                            if bytes.len() + n > 65_536 {
                                break None;
                            }
                            bytes.extend_from_slice(&buf[..n]);
                            continue;
                        }
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => (),
                        Err(_) => break None,
                    }
                }
                if status.is_none() {
                    match child.try_wait() {
                        Ok(s) => status = s,
                        Err(_) => break None,
                    }
                }
                if let Some(status) = status.filter(|_| eof) {
                    break Some((
                        String::from_utf8_lossy(&bytes).into_owned(),
                        status.success(),
                    ));
                }
                std::thread::sleep(remaining.min(Duration::from_millis(5)));
            }
        };
    if result.is_none() {
        // Negative PID addresses the process group created at spawn, even if
        // the wrapper already exited. Closing our pipe also handles descendants
        // which moved to a different group; there is no read or join left over.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        drop(stderr);
        if !matches!(child.try_wait(), Ok(Some(_))) {
            // Reap without extending the request deadline.
            let _ = std::thread::Builder::new()
                .name("muninn-probe-reaper".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
    result
}

#[cfg(not(unix))]
fn run_web_probe(_: &mut Command, _: Duration) -> Option<(String, bool)> {
    // Do not authorize cached completion on platforms without the bounded
    // pipe and process-group implementation.
    None
}

/// Parses the stderr of `ffmpeg -i`: container duration and the first video and
/// audio stream (the ones local playback maps).
pub fn parse_probe(text: &str) -> MediaProbe {
    let mut probe = MediaProbe::default();
    for line in text.lines().map(str::trim_start) {
        if probe.duration.is_none() {
            if let Some(rest) = line.strip_prefix("Duration:") {
                probe.duration = rest.split(',').next().and_then(|t| parse_clock(t.trim()));
            }
        }
        if !line.starts_with("Stream #") {
            continue;
        }
        if probe.video.is_none() && !line.contains("(attached pic)") {
            if let Some(rest) = line.split(" Video: ").nth(1) {
                probe.video = rest
                    .split(|c: char| c == ' ' || c == ',')
                    .next()
                    .map(str::to_string);
                probe.video_420_8bit = rest
                    .split(',')
                    .map(|part| {
                        part.trim()
                            .split(|c: char| c == '(' || c == ' ')
                            .next()
                            .unwrap_or("")
                    })
                    .any(|pix| pix == "yuv420p" || pix == "yuvj420p");
                continue;
            }
        }
        if probe.audio.is_none() {
            if let Some(rest) = line.split(" Audio: ").nth(1) {
                probe.audio = rest
                    .split(|c: char| c == ' ' || c == ',')
                    .next()
                    .map(str::to_string);
            }
        }
    }
    probe
}

fn parse_clock(text: &str) -> Option<f64> {
    let mut parts = text.split(':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    let seconds =
        h.parse::<f64>().ok()? * 3600.0 + m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?;
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

/// H.264 encoder for compatibility playback. The bundled FFmpeg is LGPL-only, so it has no
/// x264 (GPL); on macOS conversion uses Apple's VideoToolbox. Linux builds exist only for
/// development and tests, which run against the system ffmpeg and its libx264.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoder {
    VideoToolbox,
    X264,
}

const PLATFORM_ENCODER: Encoder = if cfg!(target_os = "macos") {
    Encoder::VideoToolbox
} else {
    Encoder::X264
};
const VIDEOTOOLBOX_ENCODER: &str = "h264_videotoolbox";
/// VideoToolbox quality, 1-100 (honoured on Apple Silicon). 65 is visually close to the
/// previous x264 `-crf 22` setting for ordinary screen and camera content.
const VIDEOTOOLBOX_QUALITY: &str = "65";

fn encoder_args(encoder: Encoder) -> Vec<&'static str> {
    match encoder {
        Encoder::VideoToolbox => vec![
            "-c:v",
            VIDEOTOOLBOX_ENCODER,
            "-q:v",
            VIDEOTOOLBOX_QUALITY,
            "-profile:v",
            "high",
            "-allow_sw",
            "1",
        ],
        Encoder::X264 => vec![
            "-c:v", "libx264", "-threads", "2", "-preset", "veryfast", "-crf", "22",
        ],
    }
}

/// FFmpeg arguments for one window of `source` as a fragmented-MP4 HLS event
/// stream in `dir`. `-ss` is an input option (before `-i`): ffmpeg seeks the
/// source, decodes from the preceding keyframe and drops frames before `offset`,
/// so playlist time 0 is exactly original time `offset` (see the module docs).
fn local_playback_args(
    source: &str,
    dir: &std::path::Path,
    encoder: Encoder,
    offset: f64,
    mode: Mode,
) -> Vec<String> {
    let mut args: Vec<String> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"]
        .iter()
        .map(|a| a.to_string())
        .collect();
    if mode == Mode::Encode && offset > 0.0 {
        args.extend(["-ss".to_string(), format!("{offset:.3}")]);
    }
    args.extend(
        ["-i", source, "-map", "0:v:0?", "-map", "0:a:0?"]
            .iter()
            .map(|a| a.to_string()),
    );
    match mode {
        Mode::Remux => args.extend(["-c", "copy"].iter().map(|a| a.to_string())),
        Mode::Encode => {
            args.extend(encoder_args(encoder).into_iter().map(String::from));
            args.extend(
                [
                    "-pix_fmt",
                    "yuv420p",
                    "-vf",
                    "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                    "-force_key_frames",
                    "expr:gte(t,n_forced*3)",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "160k",
                    "-ac",
                    "2",
                ]
                .iter()
                .map(|arg| arg.to_string()),
            );
        }
    }
    args.extend(
        [
            "-f",
            "hls",
            "-hls_time",
            "3",
            "-hls_playlist_type",
            "event",
            "-hls_segment_type",
            "fmp4",
            "-hls_fmp4_init_filename",
            "init.mp4",
            "-hls_flags",
            "independent_segments",
            "-hls_segment_filename",
        ]
        .iter()
        .map(|arg| arg.to_string()),
    );
    args.push(dir.join("seg_%05d.m4s").display().to_string());
    args.push(dir.join("index.m3u8").display().to_string());
    args
}

fn encoder_list_has_videotoolbox(encoders: &str) -> bool {
    encoders
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(VIDEOTOOLBOX_ENCODER))
}

/// Fail early, with a clear message, if this FFmpeg cannot encode with VideoToolbox.
fn ensure_encoder(ffmpeg: &str, encoder: Encoder) -> Result<()> {
    if encoder != Encoder::VideoToolbox {
        return Ok(());
    }
    let output = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| Error::other(format!("could not run ffmpeg: {e}")))?;
    if encoder_list_has_videotoolbox(&String::from_utf8_lossy(&output.stdout)) {
        Ok(())
    } else {
        Err(Error::other(
            "compatible playback needs the VideoToolbox H.264 encoder, which this ffmpeg build does not provide",
        ))
    }
}

fn explain_conversion_failure(stderr: &str) -> String {
    let detail = stderr.chars().take(2000).collect::<String>();
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("videotoolbox") || lower.contains("compression session") {
        format!("VideoToolbox H.264 encoding is not available on this Mac, so compatible playback cannot start: {detail}")
    } else {
        format!("local compatibility conversion failed: {detail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const WEBM_VIDEO: &str = "aaaaaaaaaaa";
    const WEBM_ENTRY: &str = "aaaaaaaaaaa.360";
    const DIRECT_VIDEO: &str = "bbbbbbbbbbb";
    const OTHER_ENTRY: &str = "ccccccccccc.360";

    fn sequence_fixture(incumbent_entry: &str) -> (TempDir, Arc<Core>, Arc<LocalPlayback>) {
        let (dir, core) = crate::engine::testutil::test_core(None, None);
        let mut settings = core.video.settings();
        settings.offline_mode = true;
        core.apply_settings(&settings).unwrap();
        // The probe and stop wait are controlled by the test. No child is needed.
        core.tools.write().unwrap().ffmpeg.path = Some("unused-ffmpeg-fixture".into());
        for (video, ext) in [(WEBM_VIDEO, "webm"), (DIRECT_VIDEO, "mp4")] {
            let mut entry = crate::videodb::EntryRow::new(video, "360", "360", "manual", 1);
            let path = dir.path().join(format!("{video}.{ext}"));
            std::fs::write(&path, b"fixture").unwrap();
            entry.file_path = Some(path.display().to_string());
            entry.ext = Some(ext.into());
            entry.status = crate::videodb::STATUS_COMPLETE.into();
            core.video.insert_entry(&entry).unwrap();
        }
        let dir_name = format!("{incumbent_entry}.local.1");
        let incumbent = Arc::new(LocalPlayback {
            id: 1,
            generation: AtomicU64::new(1),
            entry_id: incumbent_entry.into(),
            dir: core.paths.cache_dir.join("hls").join(&dir_name),
            dir_name,
            offset: 0.0,
            mode: Mode::Remux,
            duration: None,
            probe: MediaProbe::default(),
            target: Mutex::new(0.0),
            cancel: AtomicBool::new(false),
            done: AtomicBool::new(false),
            error: Mutex::new(None),
        });
        {
            let mut set = core.local_playbacks.lock().unwrap();
            set.next_job = 1;
            set.next_generation = 1;
            set.jobs.push(incumbent.clone());
        }
        (dir, core, incumbent)
    }

    fn open_newer_direct_watch(core: &Arc<Core>) {
        let opened = core
            .watch_open_for(DIRECT_VIDEO, false, Some(("page", 2)))
            .unwrap();
        assert_eq!(opened["playback"]["kind"], "file");
    }

    fn assert_prepare_can_be_superseded(core: &Core) {
        // These callbacks run synchronously inside prepare. Direct Watch must
        // be able to take the state mutex without needing the compatibility gate.
        assert!(core.local_playback_gate.try_lock().is_err());
        assert!(core.local_playbacks.try_lock().is_ok());
    }

    fn remux_probe() -> MediaProbe {
        MediaProbe {
            video: Some("h264".into()),
            video_420_8bit: true,
            ..MediaProbe::default()
        }
    }

    fn assert_superseded_without_publication(core: &Core, result: Result<Value>) {
        assert!(matches!(
            result,
            Err(Error::BadRequest(message)) if message == "superseded by a newer playback request"
        ));
        let set = core.local_playbacks.lock().unwrap();
        assert_eq!(set.next_job, 1);
        assert_eq!(set.next_generation, 1);
        assert_eq!(set.jobs.len(), 1);
        assert_eq!(set.jobs[0].generation.load(Ordering::SeqCst), 1);
        assert_eq!(*set.jobs[0].target.lock().unwrap(), 0.0);
        let hls = core.paths.cache_dir.join("hls");
        assert!(!hls.join(format!("{WEBM_ENTRY}.local.2")).exists());
    }

    #[test]
    fn direct_watch_supersedes_late_compatibility_watch_and_prepare() {
        // Both stale requests could adopt the running window if not rejected.
        let (_dir, core, incumbent) = sequence_fixture(WEBM_ENTRY);
        core.mark_completed(WEBM_VIDEO).unwrap();
        open_newer_direct_watch(&core);
        assert_superseded_without_publication(
            &core,
            core.watch_open_for(WEBM_VIDEO, false, Some(("page", 1))),
        );
        assert!(core.completions().contains_key(WEBM_VIDEO));
        assert_superseded_without_publication(
            &core,
            core.prepare_local_playback_for(WEBM_ENTRY, Some(15.0), Some(("page", 1))),
        );
        assert!(!incumbent.cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn direct_watch_sequence_is_scoped_to_its_client_and_checked_after_validation() {
        let (_dir, core, _) = sequence_fixture(OTHER_ENTRY);
        open_newer_direct_watch(&core);
        assert!(matches!(
            core.watch_open_for("invalid", false, Some(("page", 3))),
            Err(Error::BadRequest(message)) if message == "invalid video_id"
        ));
        // A bad ID must not move the watermark. Equal sequences are still retries.
        open_newer_direct_watch(&core);
        assert!(core
            .watch_open_for(DIRECT_VIDEO, false, Some(("other-page", 1)))
            .is_ok());
        assert!(core.watch_open(DIRECT_VIDEO, false).is_ok());
        assert!(core.watch_open_for_web(DIRECT_VIDEO, false).is_ok());
    }

    #[test]
    fn direct_watch_during_probe_prevents_prepare_cancellation() {
        let (_dir, core, incumbent) = sequence_fixture(OTHER_ENTRY);
        let result = core.prepare_local_playback_with(
            WEBM_ENTRY,
            None,
            Some(("page", 1)),
            false,
            |_, _, _| {
                assert_prepare_can_be_superseded(&core);
                open_newer_direct_watch(&core);
                remux_probe()
            },
            |_| panic!("a superseded prepare must not stop the incumbent"),
        );
        assert_superseded_without_publication(&core, result);
        assert!(!incumbent.cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn direct_watch_during_stop_wait_prevents_prepare_publication() {
        let (_dir, core, incumbent) = sequence_fixture(OTHER_ENTRY);
        let result = core.prepare_local_playback_with(
            WEBM_ENTRY,
            None,
            Some(("page", 1)),
            false,
            |_, _, _| remux_probe(),
            |job| {
                assert!(std::ptr::eq(job, incumbent.as_ref()));
                assert!(job.cancel.load(Ordering::SeqCst));
                assert_prepare_can_be_superseded(&core);
                open_newer_direct_watch(&core);
                // The cancellation already committed; simulate the worker exiting.
                job.done.store(true, Ordering::SeqCst);
                Ok(())
            },
        );
        assert_superseded_without_publication(&core, result);
        assert!(incumbent.cancel.load(Ordering::SeqCst));
        assert!(incumbent.done.load(Ordering::SeqCst));
    }

    #[cfg(unix)]
    #[test]
    fn web_probe_deadline_includes_stderr_after_wrapper_exit() {
        let mut wrapper = Command::new("sh");
        wrapper.args(["-c", "sleep 8 >&2 & echo wrapper >&2; exit 0"]);
        let started = Instant::now();
        assert!(run_web_probe(&mut wrapper, Duration::from_millis(150)).is_none());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "an inherited stderr pipe extended the probe deadline"
        );
    }

    fn pairs(args: &[String], flag: &str) -> Vec<String> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].clone())
            .collect()
    }

    #[test]
    fn macos_encodes_with_videotoolbox_and_never_uses_x264() {
        let args = local_playback_args(
            "/in/video.mkv",
            std::path::Path::new("/hls"),
            Encoder::VideoToolbox,
            0.0,
            Mode::Encode,
        );
        assert_eq!(pairs(&args, "-c:v"), ["h264_videotoolbox"]);
        assert_eq!(pairs(&args, "-q:v"), ["65"]);
        assert_eq!(pairs(&args, "-profile:v"), ["high"]);
        assert!(!args
            .iter()
            .any(|a| a.contains("x264") || a == "-crf" || a == "-preset"));
        assert_eq!(
            PLATFORM_ENCODER == Encoder::VideoToolbox,
            cfg!(target_os = "macos")
        );
    }

    #[test]
    fn development_builds_keep_the_system_x264_arguments() {
        let args = local_playback_args(
            "/in/video.mkv",
            std::path::Path::new("/hls"),
            Encoder::X264,
            0.0,
            Mode::Encode,
        );
        assert_eq!(pairs(&args, "-c:v"), ["libx264"]);
        assert_eq!(pairs(&args, "-preset"), ["veryfast"]);
        assert_eq!(pairs(&args, "-crf"), ["22"]);
    }

    #[test]
    fn keeps_pixel_format_scale_keyframes_and_aac_for_every_encoder() {
        for encoder in [Encoder::VideoToolbox, Encoder::X264] {
            let args = local_playback_args(
                "/in/video.mkv",
                std::path::Path::new("/hls"),
                encoder,
                0.0,
                Mode::Encode,
            );
            assert_eq!(pairs(&args, "-pix_fmt"), ["yuv420p"]);
            assert_eq!(pairs(&args, "-vf"), ["scale=trunc(iw/2)*2:trunc(ih/2)*2"]);
            assert_eq!(
                pairs(&args, "-force_key_frames"),
                ["expr:gte(t,n_forced*3)"]
            );
            assert_eq!(pairs(&args, "-c:a"), ["aac"]);
            assert_eq!(pairs(&args, "-b:a"), ["160k"]);
            assert_eq!(pairs(&args, "-hls_segment_type"), ["fmp4"]);
            assert_eq!(pairs(&args, "-i"), ["/in/video.mkv"]);
            assert_eq!(args[args.len() - 2], "/hls/seg_%05d.m4s");
            assert_eq!(args[args.len() - 1], "/hls/index.m3u8");
        }
    }

    #[test]
    fn input_seek_precedes_the_input_and_remux_copies_from_the_start() {
        let args = local_playback_args(
            "/in/video.webm",
            std::path::Path::new("/hls"),
            Encoder::X264,
            45.0,
            Mode::Encode,
        );
        let ss = args.iter().position(|a| a == "-ss").unwrap();
        let input = args.iter().position(|a| a == "-i").unwrap();
        assert!(ss < input, "-ss must be an input option: {args:?}");
        assert_eq!(args[ss + 1], "45.000");
        assert!(
            !args
                .iter()
                .any(|a| a == "-output_ts_offset" || a == "-copyts"),
            "window-relative timeline"
        );
        // The start of a window is not a seek.
        let from_zero = local_playback_args(
            "/in/video.webm",
            std::path::Path::new("/hls"),
            Encoder::X264,
            0.0,
            Mode::Encode,
        );
        assert!(!from_zero.iter().any(|a| a == "-ss"));
        let remux = local_playback_args(
            "/in/video.mkv",
            std::path::Path::new("/hls"),
            Encoder::VideoToolbox,
            0.0,
            Mode::Remux,
        );
        assert_eq!(pairs(&remux, "-c"), ["copy"]);
        assert!(
            !remux.iter().any(|a| a == "-c:v"
                || a == "-c:a"
                || a == "-ss"
                || a.contains("x264")
                || a.contains("videotoolbox")),
            "{remux:?}"
        );
        assert_eq!(pairs(&remux, "-hls_segment_type"), ["fmp4"]);
    }

    #[test]
    fn window_starts_a_segment_boundary_before_the_target_and_never_before_zero() {
        assert_eq!(window_start(0.0, Mode::Encode), 0.0);
        assert_eq!(window_start(3.0, Mode::Encode), 0.0);
        assert_eq!(window_start(50.0, Mode::Encode), 45.0);
        assert_eq!(window_start(353.0, Mode::Encode), 348.0);
        assert_eq!(window_start(f64::NAN, Mode::Encode), 0.0);
        assert_eq!(window_start(353.0, Mode::Remux), 0.0);
        for t in [4.0, 7.9, 50.0, 353.4, 7200.0] {
            let start = window_start(t, Mode::Encode);
            assert!(
                start <= t - 3.0 + 1e-9 && t - start < 6.0 + 1e-9,
                "{t} -> {start}"
            );
            assert_eq!(start % SEGMENT_SECONDS, 0.0);
        }
    }

    #[test]
    fn readiness_is_measured_on_the_original_timeline() {
        let playlist = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:3.0,\nseg_00000.m4s\n#EXTINF:3.0,\nseg_00001.m4s\n";
        // Window starts at 350 s, so 6 s prepared reaches 356 s.
        let at_353 = window_state(playlist, 350.0, 353.0);
        assert_eq!(
            (
                at_353.segments,
                at_353.prepared_seconds,
                at_353.finished,
                at_353.ready
            ),
            (2, 6.0, false, true)
        );
        assert!(
            !window_state(playlist, 350.0, 356.0).ready,
            "needs a margin past the target"
        );
        // The same 6 s of media would be far too little for a target the window has not reached.
        assert!(
            !window_state(playlist, 0.0, 353.0).ready,
            "a prefix from 0 does not cover 353 s"
        );
        assert!(!window_state("#EXTM3U\n", 0.0, 0.0).ready);
        let finished = format!("{playlist}#EXT-X-ENDLIST\n");
        assert!(
            window_state(&finished, 0.0, 500.0).ready,
            "a finished window is playable"
        );
    }

    #[test]
    fn resume_rule_matches_the_player() {
        assert_eq!(resume_position(5.0, Some(100.0)), 0.0);
        assert_eq!(resume_position(353.0, Some(900.0)), 353.0);
        assert_eq!(resume_position(895.0, Some(900.0)), 0.0);
        assert_eq!(resume_position(353.0, None), 353.0);
    }

    #[test]
    fn probe_output_picks_remux_only_for_h264_aac_by_stream_info() {
        let h264 = "Input #0, matroska,webm, from 'x.webm':\n  Duration: 00:01:30.04, start: 0.000000, bitrate: 900 kb/s\n  Stream #0:0: Video: h264 (High), yuv420p(tv, bt709, progressive), 320x180, 30 fps, 30 tbr, 1k tbn\n  Stream #0:1(eng): Audio: aac (LC), 48000 Hz, stereo, fltp\n";
        let probe = parse_probe(h264);
        assert!((probe.duration.unwrap() - 90.04).abs() < 1e-6);
        assert_eq!(
            (
                probe.video.as_deref(),
                probe.audio.as_deref(),
                probe.video_420_8bit
            ),
            (Some("h264"), Some("aac"), true)
        );
        assert_eq!(probe.mode(), Mode::Remux);
        let av1 = "  Duration: 00:00:04.00, start: 0.0\n  Stream #0:0: Video: av1 (Main), yuv420p(tv), 160x90\n  Stream #0:1: Audio: opus, 48000 Hz, stereo, fltp\n";
        assert_eq!(parse_probe(av1).mode(), Mode::Encode);
        let vp9 = "  Stream #0:0: Video: vp9 (Profile 0), yuv420p(tv), 160x90\n";
        assert_eq!(parse_probe(vp9).mode(), Mode::Encode);
        let opus = "  Stream #0:0: Video: h264 (High), yuv420p, 160x90\n  Stream #0:1: Audio: opus, 48000 Hz\n";
        assert_eq!(
            parse_probe(opus).mode(),
            Mode::Encode,
            "h264 with opus still needs an audio encode"
        );
        let ten_bit = "  Stream #0:0: Video: h264 (High 10), yuv420p10le(tv), 160x90\n  Stream #0:1: Audio: aac (LC), 48000 Hz\n";
        assert_eq!(
            parse_probe(ten_bit).mode(),
            Mode::Encode,
            "10-bit H.264 is not hardware/WebKit friendly"
        );
        let silent =
            parse_probe("  Stream #0:0: Video: h264 (Main), yuv420p(progressive), 160x90\n");
        assert_eq!(silent.mode(), Mode::Remux);
        assert_eq!(parse_probe("garbage").mode(), Mode::Encode);
        assert_eq!(
            parse_probe("  Duration: N/A, bitrate: N/A\n").duration,
            None
        );
    }

    #[test]
    fn detects_the_videotoolbox_encoder_in_the_encoder_list() {
        let list = "Encoders:\n V..... libopenh264 OpenH264\n V..... h264_videotoolbox VideoToolbox H.264 Encoder\n A....D aac AAC\n";
        assert!(encoder_list_has_videotoolbox(list));
        assert!(!encoder_list_has_videotoolbox(
            "Encoders:\n V....D mpeg4 MPEG-4 part 2\n"
        ));
        // The name must be the encoder column, not a word inside a description.
        assert!(!encoder_list_has_videotoolbox(
            "Encoders:\n V..... other uses h264_videotoolbox internally\n"
        ));
    }

    #[test]
    fn videotoolbox_failures_get_a_clear_message() {
        let message = explain_conversion_failure(
            "[h264_videotoolbox @ 0x1] cannot create compression session: -12908",
        );
        assert!(message.starts_with("VideoToolbox H.264 encoding is not available on this Mac"));
        assert!(message.contains("-12908"));
        assert!(explain_conversion_failure("Invalid data found")
            .starts_with("local compatibility conversion failed"));
    }
}
