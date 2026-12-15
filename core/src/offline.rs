//! Network policy shared by CLI, UI, workers and the embedded browser proxy.
use crate::settings::Settings;
use crate::videodb::{STATUS_CANCELED, STATUS_FAILED, STATUS_QUEUED};
use crate::ytdlp::{Fetcher, HttpResponse};
use crate::{Core, Error, Result};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

pub(crate) const OFFLINE_MESSAGE: &str =
    "Offline mode is on. Reconnect in Settings to fetch new content.";

pub(crate) struct OfflineFetcher {
    pub core: Weak<Core>,
    pub inner: Arc<dyn Fetcher>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{testutil::test_core, RunningJob};
    use crate::videodb::{EntryRow, STATUS_DOWNLOADING};
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    struct Network(AtomicUsize);
    impl Fetcher for Network {
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        }
    }
    #[test]
    fn offline_blocks_remote_work_but_preserves_cached_channel_pages_and_local_playback() {
        let network = Arc::new(Network(AtomicUsize::new(0)));
        let (_dir, core) = test_core(None, Some(network.clone()));
        core.set_now_for_tests(Some(100_000_000));
        core.video.kv_put("channel-videos:UCabcdefghijklmnopqrstuv:0",&json!({"updated_at":1,"items":[{"video_id":"aaaaaaaaaaa","title":"Cached upload"}]}).to_string()).unwrap();
        let mut settings = core.video.settings();
        settings.offline_mode = true;
        core.apply_settings(&settings).unwrap();
        assert!(core.fetcher.get("https://example.com", 1).is_err());
        assert!(core
            .fetcher
            .request("POST", "https://example.com", &[], None, 1)
            .is_err());
        assert!(core.start_stream("aaaaaaaaaaa", false).is_err());
        core.poll_channels().unwrap();
        let page = core
            .channel_uploads("UCabcdefghijklmnopqrstuv", 0, true)
            .unwrap();
        assert_eq!(page["items"][0]["title"], "Cached upload");
        assert_eq!(page["offline"], true);
        assert!(core
            .channel_uploads("UCabcdefghijklmnopqrstuv", 25, false)
            .is_err());
        assert_eq!(network.0.load(Ordering::SeqCst), 0);
        let path = core.paths.video_dir.join("aaaaaaaaaaa.720.mp4");
        std::fs::write(&path, b"local bytes").unwrap();
        let mut entry = EntryRow::new("aaaaaaaaaaa", "720", "720", "manual", core.now());
        entry.status = "complete".into();
        entry.ext = Some("mp4".into());
        entry.file_path = Some(path.display().to_string());
        entry.size_bytes = 11;
        core.video.insert_entry(&entry).unwrap();
        let playback = core.watch_open("aaaaaaaaaaa", false).unwrap();
        assert_eq!(playback["playback"]["kind"], "file");
        assert_eq!(playback["playback"]["ready"], true);
        settings.offline_mode = false;
        core.apply_settings(&settings).unwrap();
        core.fetcher.get("https://example.com", 1).unwrap();
        assert_eq!(network.0.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn offline_revision_remembers_a_reconnect_without_counting_other_saves() {
        let (_dir, core) = test_core(None, None);
        let snapshot = || core.with_offline_mode(|offline, revision| (offline, revision));
        let mut settings = core.video.settings();
        assert_eq!(snapshot(), (false, 0));
        core.apply_settings(&settings).unwrap();
        assert_eq!(snapshot(), (false, 0));
        settings.offline_mode = true;
        core.apply_settings(&settings).unwrap();
        core.apply_settings(&settings).unwrap();
        assert_eq!(snapshot(), (true, 1));
        settings.offline_mode = false;
        core.apply_settings(&settings).unwrap();
        assert_eq!(snapshot(), (false, 1));
        // No receiver was subscribed at either commit. A late waiter for the
        // old revision must still see the transition, even after reconnecting.
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            core.wait_for_offline_transition(0),
        )
        .await
        .expect("late subscriber missed the Offline transition");
    }

    #[tokio::test]
    async fn offline_watch_starts_from_persisted_settings() {
        let (dir, core) = test_core(None, None);
        let mut settings = core.video.settings();
        settings.offline_mode = true;
        core.apply_settings(&settings).unwrap();
        drop(core);

        let reopened = Core::open(crate::CoreConfig {
            data_dir: dir.path().to_path_buf(),
            tool_dirs: Some(vec![]),
            ..Default::default()
        })
        .unwrap();
        let (offline, revision) =
            reopened.with_offline_mode(|offline, revision| (offline, revision));
        assert!(offline);
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reopened.wait_for_offline_transition(revision),
        )
        .await
        .expect("watch did not see persisted Offline mode");
    }

    #[test]
    fn offline_cancellation_requeues_after_worker_stops_but_explicit_cancel_does_not() {
        let (_dir, core) = test_core(None, None);
        let mut entry = EntryRow::new("aaaaaaaaaaa", "720", "720", "manual", core.now());
        entry.status = STATUS_DOWNLOADING.into();
        core.video.insert_entry(&entry).unwrap();
        let job = Arc::new(RunningJob {
            cancel: false.into(),
            started_at: core.now(),
        });
        core.running
            .lock()
            .unwrap()
            .insert(entry.id.clone(), job.clone());
        let mut settings = core.video.settings();
        settings.offline_mode = true;
        core.apply_settings(&settings).unwrap();
        assert!(job.cancel.load(Ordering::SeqCst));
        core.requeue_offline_jobs();
        assert_eq!(
            core.video.get_entry(&entry.id).unwrap().unwrap().status,
            STATUS_DOWNLOADING
        );
        core.video
            .set_status(&entry.id, STATUS_CANCELED, None, core.now())
            .unwrap();
        core.running.lock().unwrap().remove(&entry.id);
        core.requeue_offline_jobs();
        assert_eq!(
            core.video.get_entry(&entry.id).unwrap().unwrap().status,
            STATUS_QUEUED
        );
        core.cancel(&entry.id).unwrap();
        core.requeue_offline_jobs();
        assert_eq!(
            core.video.get_entry(&entry.id).unwrap().unwrap().status,
            STATUS_CANCELED
        );
    }
}
impl Fetcher for OfflineFetcher {
    fn get(&self, url: &str, max: u64) -> Result<Vec<u8>> {
        self.core
            .upgrade()
            .ok_or_else(|| Error::other("service stopped"))?
            .require_online()?;
        self.inner.get(url, max)
    }
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, String)],
        body: Option<&[u8]>,
        max: u64,
    ) -> Result<HttpResponse> {
        self.core
            .upgrade()
            .ok_or_else(|| Error::other("service stopped"))?
            .require_online()?;
        self.inner.request(method, url, headers, body, max)
    }
}
impl Core {
    pub fn is_offline(&self) -> bool {
        self.video.settings().offline_mode
    }
    pub fn require_online(&self) -> Result<()> {
        if self.is_offline() {
            Err(Error::Conflict(OFFLINE_MESSAGE.into()))
        } else {
            Ok(())
        }
    }
    /// Order a short state transition against `apply_settings` in this Core.
    /// The revision advances on an Offline transition, even if the app later
    /// goes back online. Keep the callback short (e.g. publishing state and a
    /// bounded audit record); it must not wait on network work or reenter this gate.
    pub fn with_offline_mode<T>(&self, transition: impl FnOnce(bool, u64) -> T) -> T {
        let mode = self.offline_mode.lock().unwrap_or_else(|e| e.into_inner());
        let (offline, revision) = *mode.borrow();
        transition(offline, revision)
    }

    /// Wait until an operation admitted at `revision` must stop. Watch checks
    /// the retained snapshot on subscription and wakes on subsequent changes.
    pub async fn wait_for_offline_transition(&self, revision: u64) {
        // Subscribe under the commit gate, but never hold it across the await.
        let mut mode = self
            .offline_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subscribe();
        let _ = mode
            .wait_for(|&(offline, current)| offline || current != revision)
            .await;
    }

    pub fn apply_settings(&self, settings: &Settings) -> Result<()> {
        let was_offline = {
            let mode = self.offline_mode.lock().unwrap_or_else(|e| e.into_inner());
            let (was_offline, revision) = *mode.borrow();
            self.video.put_settings(settings)?;
            if settings.offline_mode != was_offline {
                let revision = if settings.offline_mode {
                    revision.wrapping_add(1)
                } else {
                    revision
                };
                // Publish only after a successful write, still under the gate.
                // Retain this value even when there are no receivers yet.
                mode.send_replace((settings.offline_mode, revision));
            }
            was_offline
        };
        if self.is_offline() && !was_offline {
            self.invalidate_youtube_account();
        }
        if self.is_offline() {
            let mut paused = self
                .offline_paused
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (id, job) in self
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
            {
                paused.insert(id.clone());
                job.cancel.store(true, Ordering::SeqCst);
            }
        }
        self.wake_scheduler();
        Ok(())
    }
    /// Cancellation releases network processes; queue their incomplete entries
    /// again once they have stopped. The offline scheduler leaves them queued.
    pub(crate) fn requeue_offline_jobs(&self) {
        let mut paused = self
            .offline_paused
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        paused.retain(|id| {
            if self.is_running(id) {
                return true;
            }
            if let Ok(Some(row)) = self.video.get_entry(id) {
                if matches!(row.status.as_str(), STATUS_CANCELED | STATUS_FAILED) {
                    return self
                        .video
                        .set_status(id, STATUS_QUEUED, None, self.now())
                        .is_err();
                }
            }
            false
        });
    }
}
