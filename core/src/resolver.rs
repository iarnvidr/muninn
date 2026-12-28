//! Keep a single anonymous yt-dlp interpreter ready without opening any URL.
//! The child has no socket or cookie file. Busy, missing, or incompatible
//! helpers leave the normal CLI path available to every request.
use crate::ytdlp::{search_path, ToolsStatus};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Resolver(Mutex<Option<Worker>>);

struct Worker {
    child: Child,
    replies: mpsc::Receiver<Value>,
    tools: ToolsStatus,
    selector: String,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn interpreter(bin: &Path) -> Option<PathBuf> {
    let dir = bin.parent()?;
    if bin.ends_with("yt-dlp-runtime/bin/yt-dlp") {
        return Some(dir.join("python"));
    }
    if cfg!(target_os = "linux") && bin == Path::new("/usr/local/bin/yt-dlp") {
        return Some(dir.join("python3"));
    }
    None
}

impl Worker {
    fn start(tools: &ToolsStatus, selector: &str, cancel: &AtomicBool) -> Option<Self> {
        let python = interpreter(Path::new(tools.ytdlp.path.as_ref()?))?;
        let version = tools.ytdlp.version.as_ref()?;
        let mut cmd = Command::new(python);
        cmd.args([
            "-I",
            "-u",
            "-c",
            include_str!("youtube_resolver.py"),
            "-f",
            selector,
            "--extractor-args",
            // Ask one of yt-dlp's normal clients for direct media first. The
            // full anonymous CLI remains the authority for failures and retries.
            "youtube:player_client=visionos;skip=hls,dash,translated_subs",
        ]);
        if let Some(dir) = tools.ffmpeg_dir() {
            cmd.arg("--ffmpeg-location").arg(dir);
        }
        if let (Some(name), Some(path)) = (&tools.js_runtime.name, &tools.js_runtime.path) {
            cmd.args(["--js-runtimes", &format!("{name}:{path}")]);
        }
        let mut child = cmd
            .env("PATH", search_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut output = BufReader::new(child.stdout.take()?);
        let (tx, replies) = mpsc::sync_channel(1);
        let worker = Self {
            child,
            replies,
            tools: tools.clone(),
            selector: selector.into(),
        };
        std::thread::Builder::new()
            .name("muninn-resolver".into())
            .spawn(move || loop {
                let mut line = Vec::new();
                if (&mut output)
                    .take(512 * 1024)
                    .read_until(b'\n', &mut line)
                    .is_err()
                    || !line.ends_with(b"\n")
                {
                    break;
                }
                let Ok(reply) = serde_json::from_slice(&line) else {
                    break;
                };
                if tx.send(reply).is_err() {
                    break;
                }
            })
            .ok()?;
        let hello = worker.receive(cancel, Duration::from_secs(5))?;
        (hello["version"].as_str() == Some(version.as_str())).then_some(worker)
    }

    fn receive(&self, cancel: &AtomicBool, timeout: Duration) -> Option<Value> {
        let start = Instant::now();
        while !cancel.load(Ordering::SeqCst) && start.elapsed() < timeout {
            match self.replies.recv_timeout(Duration::from_millis(25)) {
                Ok(value) => return Some(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
        None
    }
}

impl Resolver {
    pub fn warm(&self, tools: &ToolsStatus, selector: &str, shutdown: &AtomicBool) {
        if let Ok(mut slot) = self.0.try_lock() {
            if slot.is_none() && !shutdown.load(Ordering::SeqCst) {
                *slot = Worker::start(tools, selector, shutdown);
            }
        }
    }

    pub fn stop(&self) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = None;
        }
    }

    pub fn resolve(
        &self,
        tools: &ToolsStatus,
        selector: &str,
        id: &str,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Option<Value> {
        // Never queue an interactive tab behind an earlier lookup.
        let mut slot = self.0.try_lock().ok()?;
        if cancel.load(Ordering::SeqCst) || !crate::util::valid_video_id(id) {
            return None;
        }
        if slot
            .as_ref()
            .is_none_or(|w| &w.tools != tools || w.selector != selector)
        {
            *slot = Worker::start(tools, selector, cancel);
        }
        let worker = slot.as_mut()?;
        let response = writeln!(worker.child.stdin.as_mut()?, "{id}")
            .ok()
            .and_then(|_| worker.receive(cancel, timeout));
        // A canceled response must never be consumed by the next tab.
        let response = response.filter(|v| v["id"].as_str() == Some(id));
        if response.is_none() {
            *slot = None;
        }
        response
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture() -> (tempfile::TempDir, ToolsStatus) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("yt-dlp-runtime/bin");
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("python");
        std::fs::write(
            &script,
            r#"#!/bin/sh
echo '{"version":"1"}'
while read id; do
    case "$id" in
        aaaaaaaaaaa) read wait || exit ;;
        bbbbbbbbbbb) id=xxxxxxxxxxx ;;
    esac
    printf '{"id":"%s","pid":%s}\n' "$id" "$$"
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut tools = ToolsStatus::default();
        tools.ytdlp.path = Some(dir.join("yt-dlp").display().to_string());
        tools.ytdlp.version = Some("1".into());
        (root, tools)
    }

    #[test]
    fn reuses_interpreter_but_rejects_another_tabs_reply_or_updated_version() {
        let (_dir, mut tools) = fixture();
        let r = Resolver::default();
        let cancel = AtomicBool::new(false);
        let request =
            |t: &ToolsStatus, id: &str| r.resolve(t, "video", id, &cancel, Duration::from_secs(2));
        let a = request(&tools, "ccccccccccc").unwrap();
        let b = request(&tools, "ddddddddddd").unwrap();
        assert_eq!(a["pid"], b["pid"]);
        assert_ne!(a["id"], b["id"]);
        assert!(request(&tools, "bbbbbbbbbbb").is_none());
        assert!(r.0.lock().unwrap().is_none());
        tools.ytdlp.version = Some("2".into());
        assert!(request(&tools, "ccccccccccc").is_none());
    }

    #[test]
    fn timeout_and_cancel_do_not_leak_a_stale_response_into_another_tab() {
        let (_dir, tools) = fixture();
        let r = Resolver::default();
        let cancel = AtomicBool::new(false);
        r.warm(&tools, "video", &cancel);
        let request = |id| r.resolve(&tools, "video", id, &cancel, Duration::from_millis(100));
        assert!(request("aaaaaaaaaaa").is_none());
        assert!(r.0.lock().unwrap().is_none());
        r.warm(&tools, "video", &cancel);
        assert_eq!(request("ddddddddddd").unwrap()["id"], "ddddddddddd");
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(20));
                cancel.store(true, Ordering::SeqCst);
            });
            assert!(r
                .resolve(
                    &tools,
                    "video",
                    "aaaaaaaaaaa",
                    &cancel,
                    Duration::from_secs(5)
                )
                .is_none());
        });
        assert!(r.0.lock().unwrap().is_none());
    }
}
