//! Bounded updater lifecycle diagnostics, using the existing redacted JSONL sink.
use super::{transport::Event, DownloadError, Operation};
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

pub(super) struct Audit {
    core: Option<Arc<muninn_core::Core>>,
    generation: u64,
    operation: Operation,
}

impl Audit {
    pub(super) fn new(app: &AppHandle, generation: u64, operation: Operation) -> Self {
        let core = app
            .try_state::<Arc<crate::shell::Shell>>()
            .map(|shell| shell.core.clone());
        Self::for_core(core, generation, operation)
    }

    pub(super) fn for_core(
        core: Option<Arc<muninn_core::Core>>,
        generation: u64,
        operation: Operation,
    ) -> Self {
        Self {
            core,
            generation,
            operation,
        }
    }

    // Callers supply only fixed event/reason strings and bounded numeric metadata.
    // Never log a manifest, ETag, raw error, URL, or any of the downloaded bytes.
    pub(super) fn event(&self, level: &str, name: &str, mut data: Value) {
        if let Some(core) = &self.core {
            data["generation"] = json!(self.generation);
            data["operation"] = json!(self.operation.as_str());
            core.log_event(level, name, data);
        }
    }

    pub(super) fn transport(&self, event: Event) {
        if let Some((level, name, data)) = transport_entry(event) {
            self.event(level, name, data);
        }
    }

    pub(super) fn verification(&self, result: &Result<(), DownloadError>) {
        match result {
            Ok(()) => self.event("info", "updater.verification_succeeded", json!({})),
            Err(error) => self.event(
                "warn",
                "updater.verification_failed",
                json!({ "reason": error.reason }),
            ),
        }
    }
}

fn transport_entry(event: Event) -> Option<(&'static str, &'static str, Value)> {
    Some(match event {
        Event::Attempt {
            attempt,
            range_requested,
            progress,
        } => (
            "info",
            "updater.download_attempt",
            json!({
                "attempt": attempt, "range_requested": range_requested,
                "downloaded": progress.downloaded, "content_length": progress.content_length,
            }),
        ),
        Event::Response {
            attempt,
            mode,
            progress,
        } => (
            "info",
            "updater.download_response",
            json!({
                "attempt": attempt, "mode": mode.as_str(),
                "downloaded": progress.downloaded, "content_length": progress.content_length,
            }),
        ),
        Event::Progress(_) => return None, // no per-chunk JSONL spam
        Event::Failed {
            attempt,
            failure,
            progress,
        } => (
            "warn",
            "updater.download_attempt_failed",
            json!({
                "attempt": attempt, "reason": failure.code(), "http_status": failure.http_status(),
                "downloaded": progress.downloaded, "content_length": progress.content_length,
            }),
        ),
        Event::Retrying {
            attempt,
            max_attempts,
            delay,
            failure,
            progress,
            retain_partial,
        } => (
            "warn",
            "updater.download_retrying",
            json!({
                "attempt": attempt, "max_attempts": max_attempts, "delay_ms": delay.as_millis() as u64,
                "reason": failure.code(), "retain_partial": retain_partial,
                "downloaded": progress.downloaded, "content_length": progress.content_length,
            }),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::transport::{Failure, Mode, Progress};
    use std::time::Duration;

    #[test]
    fn diagnostics_distinguish_stall_retry_and_resume_without_logging_chunks() {
        let progress = Progress {
            downloaded: 3,
            content_length: Some(5),
        };
        let (_, name, data) = transport_entry(Event::Failed {
            attempt: 1,
            failure: Failure::Stalled,
            progress,
        })
        .unwrap();
        assert_eq!(name, "updater.download_attempt_failed");
        assert_eq!(
            data,
            json!({
                "attempt": 1, "reason": "no_bytes_timeout", "http_status": null,
                "downloaded": 3, "content_length": 5,
            })
        );
        let (_, name, data) = transport_entry(Event::Retrying {
            attempt: 1,
            max_attempts: 4,
            delay: Duration::from_secs(2),
            failure: Failure::Stalled,
            progress,
            retain_partial: true,
        })
        .unwrap();
        assert_eq!(name, "updater.download_retrying");
        assert_eq!(
            data,
            json!({
                "attempt": 1, "max_attempts": 4, "delay_ms": 2000, "reason": "no_bytes_timeout",
                "retain_partial": true, "downloaded": 3, "content_length": 5,
            })
        );
        let (_, _, data) = transport_entry(Event::Response {
            attempt: 2,
            mode: Mode::Resumed,
            progress,
        })
        .unwrap();
        assert_eq!(
            data,
            json!({ "attempt": 2, "mode": "resumed", "downloaded": 3, "content_length": 5 })
        );
        assert!(transport_entry(Event::Progress(progress)).is_none());
    }
}
