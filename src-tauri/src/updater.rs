//! Signature-verified, chrome-only updater lifecycle.
mod audit;
mod discovery;
mod transport;

use audit::Audit;
use serde::Serialize;
use serde_json::json;
use std::future::{pending, Future};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

pub const ENDPOINT: &str =
    "https://github.com/iarnvidr/muninn/releases/latest/download/latest.json";
const REPOSITORY: &str = "iarnvidr/muninn";
const PREVIEW_IDENTIFIER: &str = "io.github.iarnvidr.muninn.preview";

fn is_preview_app(app: &AppHandle) -> bool {
    app.config().identifier == PREVIEW_IDENTIFIER
}

/// Isolated updater fixture overrides are intentionally unavailable in release builds.
pub fn plugin_builder() -> tauri::plugin::TauriPlugin<tauri::Wry, tauri_plugin_updater::Config> {
    // Endpoint and key are pinned in the application configuration. Overrides and
    // comparator policy are configured on each updater operation below.
    tauri_plugin_updater::Builder::new().build()
}

// GitHub's latest endpoint excludes prereleases. Preview discovery is explicit;
// only this repository's fixed-tag manifest is handed to the signature verifier.
fn release_endpoint(releases: &serde_json::Value, previews: bool) -> Result<String, String> {
    let release = releases
        .as_array()
        .ok_or("Invalid release listing")?
        .iter()
        .filter(|r| r["draft"] == false && (previews || r["prerelease"] == false))
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            let version = semver::Version::parse(tag.strip_prefix('v')?).ok()?;
            if !version.pre.is_empty() || tag != format!("v{version}") {
                return None;
            }
            let manifest =
                format!("https://github.com/iarnvidr/muninn/releases/download/{tag}/latest.json");
            let has_manifest = r["assets"]
                .as_array()?
                .iter()
                .any(|a| a["name"] == "latest.json" && a["browser_download_url"] == manifest);
            has_manifest.then_some((version, manifest))
        })
        .max_by(|a, b| a.0.cmp(&b.0));
    release.map(|(_, endpoint)| if previews { endpoint } else { ENDPOINT.into() })
        .ok_or_else(|| if previews {
            "No published update is available yet.".into()
        } else {
            "No stable release has been published yet. Select ‘Stable and previews’ to receive preview updates.".into()
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PrBuild {
    number: u64,
    run_id: u64,
    sha: String,
}

/// PR builds are a discovery channel, never a Tauri updater feed. CI artifacts
/// aren't signed updater payloads and must not replace an installed application.
fn pr_build_candidates(listing: &serde_json::Value) -> Vec<PrBuild> {
    let mut candidates = Vec::new();
    if let Some(runs) = listing["workflow_runs"].as_array() {
        for run in runs {
            if run["event"] != "pull_request"
                || run["status"] != "completed"
                || run["conclusion"] != "success"
                || run["path"] != ".github/workflows/macos.yml"
                || run["head_repository"]["full_name"] != REPOSITORY
            {
                continue;
            }
            let (Some(run_id), Some(sha), Some(prs)) = (
                run["id"].as_u64(),
                run["head_sha"].as_str(),
                run["pull_requests"].as_array(),
            ) else {
                continue;
            };
            if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            for pr in prs {
                let (Some(number), Some(pr_sha)) =
                    (pr["number"].as_u64(), pr["head"]["sha"].as_str())
                else {
                    continue;
                };
                if number > 0
                    && pr_sha == sha
                    && pr["head"]["repo"]["id"] == run["repository"]["id"]
                {
                    candidates.push(PrBuild {
                        number,
                        run_id,
                        sha: sha.to_owned(),
                    });
                    break;
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.run_id.cmp(&a.run_id));
    candidates
}

fn check_names_passed(checks: &serde_json::Value, sha: &str) -> bool {
    ["test", "package"].iter().all(|name| {
        checks["check_runs"].as_array().is_some_and(|runs| {
            runs.iter().any(|run| {
                run["name"] == *name
                    && run["head_sha"] == sha
                    && run["app"]["slug"] == "github-actions"
                    && run["status"] == "completed"
                    && run["conclusion"] == "success"
            })
        })
    })
}

fn contains_native_artifact(artifacts: &serde_json::Value, sha: &str) -> bool {
    artifacts["artifacts"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["name"] == "muninn-pr-preview-arm64"
                && item["expired"] == false
                && item["workflow_run"]["head_sha"] == sha
                && item["digest"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("sha256:") && s.len() == 71)
        })
    })
}

const MANIFEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MANIFEST_TIMEOUT_MESSAGE: &str =
    "Checking the update manifest timed out. Check your connection and try again.";
const MANIFEST_FAILED: &str =
    "Could not check the update manifest. Check your connection and try again.";

async fn configured_updater(
    app: &AppHandle,
    previews: bool,
    request: &RequestGuard,
    audit: &Audit,
) -> Result<tauri_plugin_updater::Updater, DownloadError> {
    let mut builder = app.updater_builder();
    let smoke_mode = debug_smoke_mode();
    let smoke_current = smoke_mode.then(current_version);
    if !smoke_mode {
        request.event(audit, "updater.listing_started", json!({}))?;
        let github = discovery::Github::new(request)?;
        let endpoint = github.release_endpoint(previews).await?;
        request.event(audit, "updater.listing_completed", json!({}))?;
        let url = url::Url::parse(&endpoint).map_err(|_| manifest_error())?;
        builder = builder.endpoints(vec![url]).map_err(|_| manifest_error())?;
    }
    #[cfg(debug_assertions)]
    if smoke_mode {
        if let (Ok(endpoint), Ok(pubkey)) = (
            std::env::var("MUNINN_UPDATER_SMOKE_ENDPOINT"),
            std::env::var("MUNINN_UPDATER_SMOKE_PUBKEY"),
        ) {
            let url = url::Url::parse(&endpoint).map_err(|_| manifest_error())?;
            if !discovery::is_loopback(&url) {
                return Err(manifest_error());
            }
            builder = builder.endpoints(vec![url]).map_err(|_| manifest_error())?;
            builder = builder.pubkey(pubkey);
        }
    }
    let request = request.clone();
    builder
        .configure_client(move |client| {
            discovery::manifest_client(client, request.clone(), smoke_mode)
        })
        .version_comparator(move |installed, release| {
            let installed_version = installed.to_string();
            let installed = smoke_current.as_deref().unwrap_or(&installed_version);
            compare_versions_policy(installed, &release.version.to_string(), smoke_mode)
                .is_ok_and(|order| order == std::cmp::Ordering::Greater)
        })
        .build()
        .map_err(|_| manifest_error())
}

fn manifest_error() -> DownloadError {
    DownloadError::new(MANIFEST_FAILED, "manifest_check_failed")
}

async fn check_manifest(
    app: &AppHandle,
    previews: bool,
    request: &RequestGuard,
    audit: &Audit,
) -> Result<Option<Update>, DownloadError> {
    let updater = configured_updater(app, previews, request, audit).await?;
    request.event(audit, "updater.manifest_check_started", json!({}))?;
    // Tauri gets exactly one (pinned or debug loopback) endpoint; the configured
    // client guards every redirect and disables automatic retries.
    request.ensure_online()?;
    let result = tokio::time::timeout(MANIFEST_TIMEOUT, updater.check()).await;
    request.ensure_online()?;
    let update = result
        .map_err(|_| DownloadError::new(MANIFEST_TIMEOUT_MESSAGE, "manifest_check_timeout"))?
        .map_err(|e| {
            DownloadError::new(
                MANIFEST_FAILED,
                signature_error_reason(&e).unwrap_or("manifest_check_failed"),
            )
        })?;
    request.event(
        audit,
        "updater.manifest_check_completed",
        json!({ "update_available": update.is_some() }),
    )?;
    Ok(update)
}

#[cfg(debug_assertions)]
fn debug_smoke_mode() -> bool {
    updater_smoke_launch(
        std::env::var_os("MUNINN_NATIVE_UI_SMOKE").as_deref(),
        std::env::args_os(),
    )
}

#[cfg(debug_assertions)]
fn updater_smoke_launch(
    enabled: Option<&std::ffi::OsStr>,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> bool {
    if enabled != Some(std::ffi::OsStr::new("1")) {
        return false;
    }
    let (mut native, mut updater) = (false, false);
    for arg in argv.skip(1) {
        native |= arg == "--native-ui-smoke";
        updater |= arg == "--updater-smoke";
    }
    native && updater
}

#[cfg(not(debug_assertions))]
fn debug_smoke_mode() -> bool {
    false
}
fn signature_error_reason(error: &tauri_plugin_updater::Error) -> Option<&'static str> {
    use tauri_plugin_updater::Error;
    match error {
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion => Some("signature_verification_failed"),
        _ => None,
    }
}

fn current_version() -> String {
    if debug_smoke_mode() {
        if let Ok(version) = std::env::var("MUNINN_UPDATER_SMOKE_CURRENT_VERSION") {
            return version;
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateStatus {
    Idle,
    Checking,
    Current {
        version: String,
    },
    Available {
        version: String,
        notes: Option<String>,
        date: Option<String>,
    },
    PrCandidate {
        pr_number: u64,
        source_sha: String,
        run_id: u64,
        url: String,
    },
    Downloading {
        version: String,
        downloaded: u64,
        content_length: Option<u64>,
    },
    Retrying {
        version: String,
        downloaded: u64,
        content_length: Option<u64>,
        attempt: u8,
        max_attempts: u8,
        retry_in_ms: u64,
        message: String,
    },
    ReadyToInstall {
        version: String,
    },
    Installing {
        version: String,
    },
    Unavailable {
        reason: String,
    },
    Failed {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}
impl Default for UpdateStatus {
    fn default() -> Self {
        Self::Idle
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Check,
    Download,
    Install,
}

impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Download => "download",
            Self::Install => "install",
        }
    }
}

struct VerifiedArchive {
    update: Update,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Lifecycle {
    generation: u64,
    operation: Option<Operation>,
    ready: Option<VerifiedArchive>,
    status: UpdateStatus,
}

impl Lifecycle {
    fn status(&self) -> UpdateStatus {
        // Ready is derived from the archive itself, never a separate flag.
        match &self.ready {
            Some(archive) => UpdateStatus::ReadyToInstall {
                version: archive.update.version.clone(),
            },
            None => self.status.clone(),
        }
    }

    fn active(&self, generation: u64) -> bool {
        self.generation == generation && self.operation.is_some()
    }
}

enum Start<T> {
    Started(T),
    Unchanged(UpdateStatus),
}

pub struct UpdaterState {
    lifecycle: Mutex<Lifecycle>,
    cancelled: tokio::sync::watch::Sender<u64>,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            lifecycle: Mutex::new(Lifecycle::default()),
            cancelled: tokio::sync::watch::channel(0).0,
        }
    }
}

impl UpdaterState {
    fn lock(&self) -> MutexGuard<'_, Lifecycle> {
        self.lifecycle.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> UpdateStatus {
        self.lock().status()
    }

    fn ensure_idle(s: &Lifecycle) -> Result<(), String> {
        if s.operation.is_some() {
            Err("an update operation is already in progress".into())
        } else {
            Ok(())
        }
    }

    fn begin_online(
        &self,
        operation: Operation,
        core: Option<&muninn_core::Core>,
        blocked: Option<&str>,
        started: impl FnOnce(u64),
    ) -> Result<Start<(u64, u64)>, String> {
        let mut s = self.lock();
        Self::ensure_idle(&s)?;
        // Check (including a blocked check) must not discard a verified archive.
        // A redundant Download also leaves it alone. Cancel/channel change is explicit.
        if s.ready.is_some() {
            return Ok(Start::Unchanged(s.status()));
        }
        // Lifecycle first, settings gate second. An Offline commit must not
        // interleave with admission, revision capture or the start audit.
        Ok(with_offline_mode(core, |offline, revision| {
            if let Some(reason) = blocked.or(offline.then_some(OFFLINE_REASON)) {
                s.status = UpdateStatus::Unavailable {
                    reason: reason.into(),
                };
                return Start::Unchanged(s.status());
            }
            s.generation = s.generation.wrapping_add(1);
            s.operation = Some(operation);
            s.status = UpdateStatus::Checking;
            started(s.generation);
            Start::Started((s.generation, revision))
        }))
    }

    #[cfg(test)]
    fn begin(
        &self,
        operation: Operation,
        blocked: Option<&str>,
        started: impl FnOnce(u64),
    ) -> Result<Start<u64>, String> {
        self.begin_online(operation, None, blocked, started)
            .map(|start| match start {
                Start::Started((g, _)) => Start::Started(g),
                Start::Unchanged(status) => Start::Unchanged(status),
            })
    }

    fn begin_install(
        &self,
        core: Option<&muninn_core::Core>,
        started: impl FnOnce(u64),
    ) -> Result<(u64, u64, VerifiedArchive), String> {
        let mut s = self.lock();
        Self::ensure_idle(&s)?;
        let (archive, offline_revision) = with_offline_mode(core, |offline, revision| {
            if offline {
                return Err(OFFLINE_REASON);
            }
            let archive = s
                .ready
                .take()
                .ok_or("download a verified update before installing")?;
            s.generation = s.generation.wrapping_add(1);
            s.operation = Some(Operation::Install);
            s.status = UpdateStatus::Installing {
                version: archive.update.version.clone(),
            };
            Ok((archive, revision))
        })?;
        started(s.generation);
        Ok((s.generation, offline_revision, archive))
    }

    fn with_active(&self, g: u64, apply: impl FnOnce(&mut Lifecycle)) -> bool {
        let mut s = self.lock();
        if !s.active(g) {
            return false;
        }
        // Write the audit record under the same lock as its transition. A cancel
        // must not overtake an accepted event, or allow stale generation events.
        apply(&mut s);
        true
    }

    fn finish(&self, g: u64, apply: impl FnOnce(&mut Lifecycle)) -> bool {
        self.with_active(g, |s| {
            apply(s);
            s.operation = None;
        })
    }

    fn cancel(&self, cancelled: impl FnOnce(u64, Operation)) -> Result<(), String> {
        let mut s = self.lock();
        if s.operation == Some(Operation::Install) {
            return Err("an update cannot be cancelled while installing".into());
        }
        let previous = s
            .operation
            .take()
            .or_else(|| s.ready.is_some().then_some(Operation::Download));
        if let Some(operation) = previous {
            cancelled(s.generation, operation);
        }
        s.generation = s.generation.wrapping_add(1);
        s.ready = None;
        s.status = UpdateStatus::Idle;
        self.cancelled.send_replace(s.generation);
        Ok(())
    }

    fn active(&self, g: u64) -> bool {
        self.lock().active(g)
    }

    async fn wait_cancelled(&self, g: u64) {
        // Subscribe first so a cancel between the active check and changed() isn't lost.
        let mut cancelled = self.cancelled.subscribe();
        while self.active(g) {
            if cancelled.changed().await.is_err() {
                break;
            }
        }
    }
}

fn compare_versions_policy(
    current: &str,
    candidate: &str,
    allow_smoke_prerelease: bool,
) -> Result<std::cmp::Ordering, String> {
    let a = semver::Version::parse(current.trim_start_matches('v'))
        .map_err(|e| format!("invalid installed version: {e}"))?;
    let b = semver::Version::parse(candidate.trim_start_matches('v'))
        .map_err(|e| format!("invalid release version: {e}"))?;
    // Preview releases are never production updates. The explicit smoke policy
    // permits only smoke-to-smoke comparisons; semver ordering still determines
    // whether the smoke build is newer (and prevents cross-family upgrades).
    if !b.pre.is_empty() && (!allow_smoke_prerelease || !b.pre.as_str().starts_with("smoke.")) {
        return Ok(std::cmp::Ordering::Less);
    }
    if allow_smoke_prerelease && !a.pre.is_empty() && !a.pre.as_str().starts_with("smoke.") {
        return Ok(std::cmp::Ordering::Less);
    }
    Ok(b.cmp(&a))
}
fn compare_versions(current: &str, candidate: &str) -> Result<std::cmp::Ordering, String> {
    compare_versions_policy(current, candidate, debug_smoke_mode())
}
fn trusted(w: &tauri::Webview) -> Result<(), String> {
    if w.label() == "chrome" {
        Ok(())
    } else {
        Err("updater commands are restricted to the Muninn UI".into())
    }
}
#[tauri::command]
pub async fn updater_status(
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<UpdaterState>>,
) -> Result<UpdateStatus, String> {
    trusted(&webview)?;
    Ok(state.status())
}
const OFFLINE_REASON: &str = "updates are unavailable in offline mode";

fn core(app: &AppHandle) -> Option<Arc<muninn_core::Core>> {
    app.try_state::<Arc<crate::shell::Shell>>()
        .map(|shell| shell.core.clone())
}

fn with_offline_mode<T>(core: Option<&muninn_core::Core>, apply: impl FnOnce(bool, u64) -> T) -> T {
    match core {
        Some(core) => core.with_offline_mode(apply),
        None => apply(false, 0),
    }
}

#[derive(Clone)]
struct RequestGuard {
    // Tauri may keep the configured client hook in Update, which Ready retains.
    // Do not make the hook an owning reference back to the lifecycle.
    state: Weak<UpdaterState>,
    g: u64,
    core: Option<Arc<muninn_core::Core>>,
    offline_revision: u64,
}

impl RequestGuard {
    // Lifecycle first, settings gate second, as in install and final publication.
    // Authorize a publication and write its audit in the same critical section:
    // neither Cancel nor an Offline commit can overtake an accepted event.
    fn with_online<T>(
        &self,
        apply: impl FnOnce(&mut Lifecycle) -> T,
    ) -> Result<T, transport::Failure> {
        use transport::Failure;
        let state = self.state.upgrade().ok_or(Failure::Cancelled)?;
        let mut lifecycle = state.lock();
        if !lifecycle.active(self.g) {
            return Err(Failure::Cancelled);
        }
        with_offline_mode(self.core.as_deref(), |offline, revision| {
            if offline || revision != self.offline_revision {
                Err(Failure::Offline)
            } else {
                Ok(apply(&mut lifecycle))
            }
        })
    }

    fn block(&self) -> Option<transport::Failure> {
        self.with_online(|_| ()).err()
    }

    fn ensure_online(&self) -> Result<(), DownloadError> {
        self.with_online(|_| ()).map_err(DownloadError::blocked)
    }

    fn event(
        &self,
        audit: &Audit,
        name: &str,
        data: serde_json::Value,
    ) -> Result<(), DownloadError> {
        self.with_online(|_| audit.event("info", name, data))
            .map_err(DownloadError::blocked)
    }

    fn publish_verification(
        &self,
        audit: &Audit,
        result: &Result<(), DownloadError>,
    ) -> Result<(), transport::Failure> {
        self.with_online(|_| audit.verification(result))
    }

    fn archive_event(
        &self,
        audit: &Audit,
        version: &str,
        last_log: &mut tokio::time::Instant,
        event: transport::Event,
    ) -> Result<(), transport::Failure> {
        self.with_online(|s| {
            if let Some(status) = download_status(version, event) {
                s.status = status;
            }
            if let transport::Event::Progress(progress) = event {
                if last_log.elapsed() >= std::time::Duration::from_secs(5) {
                    *last_log = tokio::time::Instant::now();
                    audit.event(
                        "info",
                        "updater.download_progress",
                        json!({
                            "downloaded": progress.downloaded,
                            "content_length": progress.content_length,
                        }),
                    );
                }
            }
            audit.transport(event);
        })
    }

    async fn wait_offline(&self) {
        match &self.core {
            Some(core) => core
                .wait_for_offline_transition(self.offline_revision)
                .await,
            None => pending().await,
        }
    }
}

#[tauri::command]
pub async fn updater_check(
    app: AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<UpdaterState>>,
    include_previews: Option<bool>,
    include_pr_builds: Option<bool>,
) -> Result<UpdateStatus, String> {
    trusted(&webview)?;
    let pr_builds = include_pr_builds.unwrap_or(false);
    let previews = include_previews.unwrap_or(false);
    let core = core(&app);
    let blocked = (is_preview_app(&app) && !pr_builds).then_some(
        "Muninn Preview uses the PR build channel; production updates cannot replace it.",
    );
    let operation = Operation::Check;
    let start = state.begin_online(operation, core.as_deref(), blocked, |g| {
        Audit::for_core(core.clone(), g, operation).event(
            "info",
            "updater.check_started",
            json!({ "previews": previews, "pr_builds": pr_builds }),
        );
    })?;
    let (g, offline_revision) = match start {
        Start::Started(admission) => admission,
        Start::Unchanged(status) => return Ok(status),
    };
    let state = state.inner().clone();
    let audit = Audit::for_core(core.clone(), g, operation);
    let request = RequestGuard {
        state: Arc::downgrade(&state),
        g,
        core,
        offline_revision,
    };
    tauri::async_runtime::spawn(async move {
        let check = async {
            if pr_builds {
                let build = discovery::Github::new(&request)?.latest_pr_build().await?;
                return Ok(UpdateStatus::PrCandidate {
                    pr_number: build.number,
                    source_sha: build.sha,
                    run_id: build.run_id,
                    url: format!(
                        "https://github.com/{REPOSITORY}/actions/runs/{}",
                        build.run_id
                    ),
                });
            }
            let update = check_manifest(&app, previews, &request, &audit).await?;
            if let Some(update) = update {
                let order = compare_versions(&current_version(), &update.version)
                    .map_err(|error| DownloadError::new(error, "invalid_version"))?;
                if order == std::cmp::Ordering::Greater {
                    return Ok(UpdateStatus::Available {
                        version: update.version,
                        notes: update.body,
                        date: update.date.map(|d| d.to_string()),
                    });
                }
            }
            Ok(UpdateStatus::Current {
                version: current_version(),
            })
        };
        run_check(&state, &request, &audit, check).await;
    });
    Ok(UpdateStatus::Checking)
}

async fn run_check(
    state: &UpdaterState,
    request: &RequestGuard,
    audit: &Audit,
    check: impl Future<Output = Result<UpdateStatus, DownloadError>>,
) {
    let g = request.g;
    let result = tokio::select! {
        biased;
        _ = state.wait_cancelled(g) => return,
        _ = request.wait_offline() => Err(DownloadError::offline()),
        result = check => result,
    };
    state.finish(g, |s| {
        // Offline may commit after the work branch wins the select. Decide the
        // published outcome and audit it together under the settings gate.
        with_offline_mode(request.core.as_deref(), |offline, revision| {
            let result = if offline || revision != request.offline_revision {
                Err(DownloadError::offline())
            } else {
                result
            };
            s.status = result.unwrap_or_else(|error| UpdateStatus::Unavailable {
                reason: error.message,
            });
            let outcome = match s.status {
                UpdateStatus::Available { .. } => "available",
                UpdateStatus::PrCandidate { .. } => "pr_candidate",
                UpdateStatus::Current { .. } => "current",
                _ => "unavailable",
            };
            let level = if outcome == "unavailable" {
                "warn"
            } else {
                "info"
            };
            audit.event(
                level,
                "updater.check_finished",
                json!({ "outcome": outcome }),
            );
        });
    });
}

#[derive(Debug)]
struct DownloadError {
    message: String,
    reason: &'static str,
}

impl DownloadError {
    fn new(message: impl Into<String>, reason: &'static str) -> Self {
        Self {
            message: message.into(),
            reason,
        }
    }

    fn offline() -> Self {
        Self::new(OFFLINE_REASON, "offline")
    }

    fn blocked(failure: transport::Failure) -> Self {
        match failure {
            transport::Failure::Offline => Self::offline(),
            _ => Self::new("Update operation cancelled.", "cancelled"),
        }
    }

    fn status(self) -> UpdateStatus {
        UpdateStatus::Failed {
            message: self.message,
            reason: Some(self.reason.into()),
        }
    }
}

fn verify_payload(update: &Update, bytes: &[u8]) -> Result<(), DownloadError> {
    update.verify(bytes).map_err(|error| {
        DownloadError::new(
            "Could not verify the update archive. It was not installed.",
            signature_error_reason(&error).unwrap_or("verification_failed"),
        )
    })
}

#[tauri::command]
pub async fn updater_download(
    app: AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<UpdaterState>>,
    include_previews: Option<bool>,
    include_pr_builds: Option<bool>,
) -> Result<UpdateStatus, String> {
    trusted(&webview)?;
    if include_pr_builds.unwrap_or(false) {
        return Err("PR builds must be downloaded as separate applications from GitHub; they cannot be installed over Muninn.".into());
    }
    if is_preview_app(&app) {
        return Err("Production updates are disabled inside Muninn Preview.".into());
    }
    let previews = include_previews.unwrap_or(false);
    let core = core(&app);
    let operation = Operation::Download;
    let start = state.begin_online(operation, core.as_deref(), None, |g| {
        Audit::for_core(core.clone(), g, operation).event(
            "info",
            "updater.download_started",
            json!({ "previews": previews }),
        );
    })?;
    let (g, offline_revision) = match start {
        Start::Started(admission) => admission,
        Start::Unchanged(status) => return Ok(status),
    };
    let state = state.inner().clone();
    let audit = Audit::for_core(core.clone(), g, operation);
    let request = RequestGuard {
        state: Arc::downgrade(&state),
        g,
        core,
        offline_revision,
    };
    tauri::async_runtime::spawn(async move {
        let download = async {
            let update = tokio::select! {
                biased;
                _ = request.wait_offline() => return Err(DownloadError::offline()),
                result = check_manifest(&app, previews, &request, &audit) => result?,
            }
            .ok_or_else(|| DownloadError::new("No valid update is available.", "no_update"))?;
            require_newer(&update)?;
            let mut last_progress = transport::Progress::default();
            let mut last_log = tokio::time::Instant::now();
            let archive_request = request.clone();
            let bytes = transport::download(
                &update.download_url,
                debug_smoke_mode(),
                move || archive_request.block(),
                request.wait_offline(),
                |event| {
                    request.archive_event(&audit, &update.version, &mut last_log, event)?;
                    if let transport::Event::Failed { progress, .. } = event {
                        last_progress = progress;
                    }
                    Ok(())
                },
            )
            .await
            .map_err(|failure| {
                DownloadError::new(failure.message(last_progress), failure.code())
            })?;
            Ok((update, bytes))
        };
        run_download(&state, &request, &audit, download).await;
    });
    Ok(UpdateStatus::Checking)
}

async fn run_download(
    state: &UpdaterState,
    request: &RequestGuard,
    audit: &Audit,
    download: impl Future<Output = Result<(Update, Vec<u8>), DownloadError>>,
) {
    let g = request.g;
    let result = tokio::select! {
        biased;
        _ = state.wait_cancelled(g) => return,
        result = download => result,
    };
    let result = result.and_then(|(update, bytes)| {
        request.event(
            audit,
            "updater.download_completed",
            json!({ "downloaded": bytes.len() }),
        )?;
        // Verification can be expensive. Do not hold either lock during it.
        let result = verify_payload(&update, &bytes);
        request
            .publish_verification(audit, &result)
            .map_err(DownloadError::blocked)?;
        result.map(|()| VerifiedArchive { update, bytes })
    });
    state.finish(g, |s| {
        // Do not publish bytes if Offline won the race. If Ready won the race,
        // later Offline transitions still leave the verified archive pending.
        with_offline_mode(request.core.as_deref(), |offline, revision| {
            let result = if offline || revision != request.offline_revision {
                Err(DownloadError::offline())
            } else {
                result
            };
            match result {
                Ok(archive) => {
                    s.ready = Some(archive);
                    audit.event("info", "updater.ready_to_install", json!({}));
                }
                Err(error) => {
                    audit.event(
                        "warn",
                        "updater.download_failed",
                        json!({ "reason": error.reason, "error": error.message }),
                    );
                    s.status = error.status();
                }
            }
        });
    });
}

fn download_status(version: &str, event: transport::Event) -> Option<UpdateStatus> {
    use transport::Event;
    match event {
        Event::Attempt { progress, .. }
        | Event::Response { progress, .. }
        | Event::Progress(progress) => Some(UpdateStatus::Downloading {
            version: version.into(),
            downloaded: progress.downloaded,
            content_length: progress.content_length,
        }),
        Event::Retrying {
            attempt,
            max_attempts,
            delay,
            failure,
            progress,
            retain_partial,
        } => {
            let message = failure.message(progress);
            let progress = if retain_partial {
                progress
            } else {
                transport::Progress::default()
            };
            Some(UpdateStatus::Retrying {
                version: version.into(),
                downloaded: progress.downloaded,
                content_length: progress.content_length,
                attempt,
                max_attempts,
                retry_in_ms: delay.as_millis() as u64,
                message,
            })
        }
        Event::Failed { .. } => None,
    }
}

fn require_newer(update: &Update) -> Result<(), DownloadError> {
    let order = compare_versions(&current_version(), &update.version)
        .map_err(|e| DownloadError::new(e, "invalid_version"))?;
    if order != std::cmp::Ordering::Greater {
        return Err(DownloadError::new(
            "Release is not newer than this version.",
            "not_newer",
        ));
    }
    Ok(())
}

#[tauri::command]
pub async fn updater_install(
    app: AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<UpdaterState>>,
) -> Result<UpdateStatus, String> {
    trusted(&webview)?;
    if is_preview_app(&app) {
        return Err("Production updates cannot replace Muninn Preview.".into());
    }
    let core = core(&app);
    let operation = Operation::Install;
    let (g, offline_revision, archive) = state.begin_install(core.as_deref(), |g| {
        Audit::new(&app, g, operation).event("info", "updater.install_started", json!({}));
    })?;
    let audit = Audit::new(&app, g, operation);
    let result = (|| {
        require_newer(&archive.update)?;
        let verification = verify_payload(&archive.update, &archive.bytes);
        audit.verification(&verification);
        verification?;
        // If Offline was enabled during verification, restore the verified
        // archive. The installer itself is a non-cancellable filesystem action.
        if with_offline_mode(core.as_deref(), |offline, revision| {
            offline || revision != offline_revision
        }) {
            return Err(DownloadError::new(OFFLINE_REASON, "offline"));
        }
        archive.update.install(&archive.bytes).map_err(|error| {
            DownloadError::new(
                error.to_string(),
                signature_error_reason(&error).unwrap_or("install_failed"),
            )
        })
    })();
    if let Err(error) = result {
        let message = error.message.clone();
        state.finish(g, |s| {
            audit.event(
                "error",
                "updater.install_failed",
                json!({ "reason": error.reason }),
            );
            if error.reason == "offline" {
                s.ready = Some(archive);
            } else {
                s.status = error.status();
            }
        });
        return Err(message);
    }
    audit.event(
        "info",
        "updater.install_completed",
        json!({ "restart_requested": true }),
    );
    if let Some(shell) = app.try_state::<Arc<crate::shell::Shell>>() {
        shell.core.shutdown();
    }
    app.restart();
}

#[tauri::command]
pub async fn updater_cancel(
    app: AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, Arc<UpdaterState>>,
) -> Result<(), String> {
    trusted(&webview)?;
    state.cancel(|g, operation| {
        Audit::new(&app, g, operation).event("info", "updater.cancelled", json!({}));
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    fn test_core() -> (tempfile::TempDir, Arc<muninn_core::Core>) {
        let dir = tempfile::tempdir().unwrap();
        let core = muninn_core::Core::open(muninn_core::CoreConfig {
            data_dir: dir.path().to_path_buf(),
            tool_dirs: Some(vec![]),
            spawn_workers: false,
            ..Default::default()
        })
        .unwrap();
        (dir, core)
    }

    fn set_offline(core: &muninn_core::Core, offline: bool) {
        let mut settings = core.video.settings();
        settings.offline_mode = offline;
        core.apply_settings(&settings).unwrap();
    }

    fn start(state: &UpdaterState, operation: Operation) -> u64 {
        match state.begin(operation, None, |_| {}).unwrap() {
            Start::Started(g) => g,
            Start::Unchanged(_) => panic!("expected a new operation"),
        }
    }

    #[test]
    fn cancelled_generation_cannot_issue_requests_publish_or_audit() {
        let state = Arc::new(UpdaterState::default());
        let old = start(&state, Operation::Download);
        let request = RequestGuard {
            state: Arc::downgrade(&state),
            g: old,
            core: None,
            offline_revision: 0,
        };
        assert_eq!(request.block(), None);
        assert!(state.with_active(old, |s| s.status = UpdateStatus::Checking));
        state
            .cancel(|g, op| assert_eq!((g, op), (old, Operation::Download)))
            .unwrap();
        assert_eq!(state.status(), UpdateStatus::Idle);
        let next = start(&state, Operation::Check);
        assert_eq!(request.block(), Some(transport::Failure::Cancelled));
        assert!(!state.with_active(old, |_| panic!("stale event")));
        assert!(!state.finish(old, |_| panic!("stale completion")));
        assert!(state
            .begin(Operation::Check, Some(OFFLINE_REASON), |_| {})
            .is_err());
        assert!(state.active(next));
        assert_eq!(state.status(), UpdateStatus::Checking);
        assert!(state.begin_install(None, |_| {}).is_err());
    }

    #[test]
    fn terminal_audit_precedes_cancel_and_the_next_start() {
        let state = UpdaterState::default();
        let mut events = Vec::new();
        let Start::Started(g) = state
            .begin(Operation::Download, None, |_| events.push("start"))
            .unwrap()
        else {
            panic!("expected a new operation");
        };
        assert!(state.finish(g, |_| events.push("finish")));
        state
            .cancel(|_, _| panic!("operation is already finished"))
            .unwrap();
        assert!(!state.with_active(g, |_| events.push("late event")));
        assert!(matches!(
            state.begin(Operation::Check, None, |_| events.push("new start")),
            Ok(Start::Started(_))
        ));
        assert_eq!(events, ["start", "finish", "new start"]);
    }

    #[test]
    fn cancel_does_not_clear_an_installation_in_progress() {
        let state = UpdaterState::default();
        let version = "2.0.0".to_string();
        let generation = {
            let mut lifecycle = state.lock();
            lifecycle.operation = Some(Operation::Install);
            lifecycle.status = UpdateStatus::Installing {
                version: version.clone(),
            };
            lifecycle.generation
        };
        assert!(state.cancel(|_, _| {}).is_err());
        assert!(state.begin(Operation::Check, None, |_| {}).is_err());
        assert!(state.active(generation));
        assert_eq!(state.status(), UpdateStatus::Installing { version });
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_wakes_the_download_during_a_retry_delay() {
        use std::{future::poll_fn, task::Poll, time::Duration};
        use tokio::time::{sleep, Instant};

        let state = UpdaterState::default();
        let g = start(&state, Operation::Download);
        let wait = state.wait_cancelled(g);
        tokio::pin!(wait);
        // Register the waiter before cancelling, without relying on thread scheduling.
        poll_fn(|cx| {
            assert!(std::future::Future::poll(wait.as_mut(), cx).is_pending());
            Poll::Ready(())
        })
        .await;
        let start = Instant::now();
        state
            .cancel(|previous, op| assert_eq!((previous, op), (g, Operation::Download)))
            .unwrap();
        tokio::select! {
            _ = &mut wait => {},
            _ = sleep(Duration::from_secs(2)) => panic!("retry delay won over cancellation"),
        }
        assert_eq!(Instant::now(), start);
        assert_eq!(state.status(), UpdateStatus::Idle);
    }

    #[test]
    fn check_and_download_admission_respect_the_committed_mode_and_revision() {
        let (_dir, core) = test_core();
        for operation in [Operation::Check, Operation::Download] {
            let state = UpdaterState::default();
            set_offline(&core, true);
            let mut audited = None;
            let blocked = state
                .begin_online(operation, Some(&core), None, |g| audited = Some(g))
                .unwrap();
            assert!(matches!(blocked, Start::Unchanged(_)));
            assert_eq!(
                state.status(),
                UpdateStatus::Unavailable {
                    reason: OFFLINE_REASON.into(),
                }
            );
            assert_eq!(audited, None);
            assert!(state.lock().operation.is_none());
            assert_eq!(state.lock().generation, 0);

            set_offline(&core, false);
            let retained_revision = core.with_offline_mode(|_, revision| revision);
            assert_ne!(retained_revision, 0);
            let Start::Started((g, revision)) = state
                .begin_online(operation, Some(&core), None, |g| audited = Some(g))
                .unwrap()
            else {
                panic!("expected a new operation after reconnecting");
            };
            assert_eq!(audited, Some(g));
            assert_eq!(revision, retained_revision);
            assert!(state.active(g));
            assert_eq!(state.status(), UpdateStatus::Checking);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn offline_interrupts_pending_checks_even_after_a_quick_reconnect() {
        use std::time::Duration;
        use tokio::{sync::oneshot, time::timeout};

        let (_dir, core) = test_core();
        let state = Arc::new(UpdaterState::default());
        for reconnect in [false, true] {
            let Start::Started((g, offline_revision)) = state
                .begin_online(Operation::Check, Some(&core), None, |g| {
                    Audit::for_core(Some(core.clone()), g, Operation::Check).event(
                        "info",
                        "updater.check_started",
                        json!({}),
                    );
                })
                .unwrap()
            else {
                panic!("expected a new check");
            };
            let request = RequestGuard {
                state: Arc::downgrade(&state),
                g,
                core: Some(core.clone()),
                offline_revision,
            };
            let audit = Audit::for_core(Some(core.clone()), g, Operation::Check);
            let (entered, pending_io) = oneshot::channel();
            let check = tokio::spawn({
                let state = state.clone();
                async move {
                    run_check(&state, &request, &audit, async {
                        entered.send(()).unwrap();
                        pending().await
                    })
                    .await;
                }
            });
            // The biased select has registered its Offline waiter before this
            // signal. Only the mode change can wake the stalled check now.
            pending_io.await.unwrap();
            assert_eq!(state.status(), UpdateStatus::Checking);

            set_offline(&core, true);
            if reconnect {
                // No await on this current-thread runtime: the check can
                // resume only after both commits, when the mode is online again.
                set_offline(&core, false);
            }
            timeout(Duration::from_secs(1), check)
                .await
                .expect("Offline did not interrupt the pending check")
                .unwrap();
            assert!(!state.active(g));
            assert_eq!(
                state.status(),
                UpdateStatus::Unavailable {
                    reason: OFFLINE_REASON.into(),
                }
            );
            let logs = core.logs(20);
            let records = logs["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| entry["data"]["generation"].as_u64() == Some(g))
                .collect::<Vec<_>>();
            assert_eq!(records.len(), 2);
            assert_eq!(records[0]["event"], "updater.check_started");
            assert_eq!(records[1]["event"], "updater.check_finished");
            assert_eq!(records[1]["level"], "warn");
            assert_eq!(records[1]["data"]["outcome"], "unavailable");
            set_offline(&core, false);
        }
    }

    #[test]
    fn retry_state_reports_retained_bytes_only_and_the_next_delay() {
        use std::time::Duration;
        let progress = transport::Progress {
            downloaded: 3,
            content_length: Some(5),
        };
        for retain_partial in [false, true] {
            let event = transport::Event::Retrying {
                attempt: 1,
                max_attempts: 4,
                delay: Duration::from_secs(2),
                failure: transport::Failure::Stalled,
                progress,
                retain_partial,
            };
            let status = serde_json::to_value(download_status("2.0.0", event)).unwrap();
            assert_eq!(status["state"], "retrying");
            assert_eq!(status["retry_in_ms"], 2000);
            assert_eq!(status["attempt"], 1);
            assert_eq!(status["max_attempts"], 4);
            assert_eq!(status["downloaded"], if retain_partial { 3 } else { 0 });
            assert_eq!(
                status["content_length"],
                if retain_partial {
                    json!(5)
                } else {
                    json!(null)
                }
            );
        }
    }

    #[test]
    fn only_same_repository_successful_pr_runs_are_discoverable() {
        let valid = serde_json::json!({
            "id": 321, "path": ".github/workflows/macos.yml", "event": "pull_request",
            "status": "completed", "conclusion": "success",
            "head_repository": {"full_name": REPOSITORY}, "repository": {"id": 17},
            "head_sha": "0123456789abcdef0123456789abcdef01234567",
            "pull_requests": [{"number": 43, "head": {"sha": "0123456789abcdef0123456789abcdef01234567", "repo": {"id": 17}}}]
        });
        let mut foreign = valid.clone();
        foreign["id"] = 999.into();
        foreign["head_repository"]["full_name"] = "other/muninn".into();
        let mut failed = valid.clone();
        failed["id"] = 998.into();
        failed["conclusion"] = "failure".into();
        let mut stale = valid.clone();
        stale["id"] = 997.into();
        stale["pull_requests"][0]["head"]["sha"] =
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
        let builds = pr_build_candidates(
            &serde_json::json!({"workflow_runs": [foreign, failed, stale, valid]}),
        );
        assert_eq!(
            builds,
            vec![PrBuild {
                number: 43,
                run_id: 321,
                sha: "0123456789abcdef0123456789abcdef01234567".into()
            }]
        );
    }
    #[test]
    fn pr_candidates_require_green_checks_and_exact_native_artifacts() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let valid = |name: &str| {
            serde_json::json!({"name": name, "head_sha": sha,
            "app": {"slug": "github-actions"}, "status": "completed", "conclusion": "success"})
        };
        assert!(check_names_passed(
            &serde_json::json!({"check_runs": [valid("test"),valid("package")]}),
            sha
        ));
        assert!(!check_names_passed(
            &serde_json::json!({"check_runs": [valid("package")]}),
            sha
        ));
        assert!(contains_native_artifact(
            &serde_json::json!({"artifacts": [{
                "name": "muninn-pr-preview-arm64", "expired": false,
                "workflow_run": {"head_sha": sha}, "digest": format!("sha256:{}", "a".repeat(64))
            }]}),
            sha
        ));
        assert!(!contains_native_artifact(
            &serde_json::json!({"artifacts": [{
                "name": "muninn-pr-preview-arm64", "expired": true,
                "workflow_run": {"head_sha": sha}, "digest": format!("sha256:{}", "a".repeat(64))
            }]}),
            sha
        ));
    }
    #[test]
    fn published_preview_requires_opt_in_and_uses_repository_manifest() {
        let release = |tag: &str, preview: bool, draft: bool| {
            serde_json::json!({
                "tag_name": tag, "prerelease": preview, "draft": draft,
                "assets": [{"name": "latest.json", "browser_download_url":
                    format!("https://github.com/iarnvidr/muninn/releases/download/{tag}/latest.json")}]
            })
        };
        let previews = serde_json::json!([release("v0.2.16", true, false)]);
        assert!(release_endpoint(&previews, false)
            .unwrap_err()
            .contains("No stable release"));
        assert!(release_endpoint(&previews, true)
            .unwrap()
            .ends_with("/v0.2.16/latest.json"));
        let mixed = serde_json::json!([
            release("v0.2.17", true, false),
            release("v9.0.0", true, true),
            release("v0.2.16", false, false),
            release("v0.2.15", true, false)
        ]);
        assert_eq!(release_endpoint(&mixed, false).unwrap(), ENDPOINT);
        assert!(release_endpoint(&mixed, true)
            .unwrap()
            .ends_with("/v0.2.17/latest.json"));
        let mut foreign = release("v0.2.18", true, false);
        foreign["assets"][0]["browser_download_url"] = "https://example.com/latest.json".into();
        assert!(release_endpoint(&serde_json::json!([foreign]), true).is_err());
        assert!(release_endpoint(
            &serde_json::json!([release("v../escape", true, false)]),
            true
        )
        .is_err());
        assert!(release_endpoint(&serde_json::json!([]), true).is_err());
    }
    #[test]
    fn only_greater_is_eligible() {
        assert_eq!(
            compare_versions("1.2.0", "1.2.1").unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_ne!(
            compare_versions("1.2.0", "1.2.0").unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_ne!(
            compare_versions("1.2.0", "1.1.9").unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_versions("1.2.0-preview.3", "1.2.0").unwrap(),
            std::cmp::Ordering::Greater
        );
    }
    #[cfg(debug_assertions)]
    #[test]
    fn updater_smoke_requires_the_exact_opt_in_and_both_flags() {
        use std::ffi::{OsStr, OsString};

        let native = "--native-ui-smoke";
        let updater = "--updater-smoke";
        let launch = |enabled: Option<&str>, argv: &[&str]| {
            updater_smoke_launch(
                enabled.map(OsStr::new),
                argv.iter().copied().map(OsString::from),
            )
        };
        for enabled in [None, Some(""), Some("0"), Some("true")] {
            assert!(!launch(enabled, &["muninn", native, updater]));
        }
        for argv in [["muninn", native], ["muninn", updater], [native, updater]] {
            assert!(!launch(Some("1"), &argv));
        }
        assert!(launch(Some("1"), &["muninn", updater, native]));
    }

    #[test]
    fn prereleases_are_gated_by_smoke_policy() {
        assert_ne!(
            compare_versions_policy("0.2.14", "0.2.14-smoke.2", false).unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_ne!(
            compare_versions_policy("0.2.14", "0.2.14-smoke.2", true).unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_eq!(
            compare_versions_policy("0.2.14-smoke.1", "0.2.14-smoke.2", true).unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_ne!(
            compare_versions_policy("0.2.14-smoke.3", "0.2.14-smoke.2", true).unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_ne!(
            compare_versions_policy("0.2.15", "0.2.14-smoke.2", true).unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_ne!(
            compare_versions_policy("0.2.14-smoke.2", "0.2.14-smoke.2", true).unwrap(),
            std::cmp::Ordering::Greater
        );
    }
    #[test]
    fn malformed_rejected() {
        assert!(compare_versions("garbage", "1.0.0").is_err());
        assert!(compare_versions("1.0.0", "garbage").is_err());
    }
    #[test]
    fn comparator_uses_supplied_current_version() {
        assert_eq!(
            compare_versions_policy("0.2.14-smoke.2", "0.2.14-smoke.3", true).unwrap(),
            std::cmp::Ordering::Greater
        );
        assert_ne!(
            compare_versions("0.2.14-preview.4", "0.2.14-smoke.2").unwrap(),
            std::cmp::Ordering::Greater
        );
    }
}
