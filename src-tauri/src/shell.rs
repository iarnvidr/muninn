//! The browser shell: the main window with Muninn's own UI (the "chrome") and one
//! native web view per live YouTube tab laid over the chrome's content area.
//!
//! Hibernating a tab destroys its web view (the web content process goes with
//! it); the URL, scroll position and the video's playback time are kept in the
//! browsing-state DB, and the chrome shows a restore view from the content cache
//! until the live page is back.

use muninn_client::{
    tabs::{self, classify_input, Face, Input, Loc, Move, Tab, HOME_URL},
    Client,
};
use muninn_core::browsing::TabRow;
use muninn_core::model::TabIngest;
use muninn_core::Core;
use muninn_server::{EmbeddedBackend, Service};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::webview::{NewWindowResponse, WebviewBuilder};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl};

pub const MAIN: &str = "main";
pub const CHROME: &str = "chrome";
/// A clean, current Safari user agent: no Tauri/app token (Google refuses embedded browsers).
pub const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.4 Safari/605.1.15";
const INJECT_JS: &str = include_str!("../inject.js");
/// WKWebsiteDataStore identifier of the YouTube/Google store (macOS 14+): login lives here.
#[cfg(target_os = "macos")]
const YT_STORE: [u8; 16] = *b"muninn-yt-store1";

fn watch_video_ids(tabs: &[Tab]) -> Vec<String> {
    tabs.iter()
        .filter(|tab| tab.face() == Face::Watch)
        .filter_map(|tab| tab.video_id.clone())
        .collect()
}

fn pending_imports(rows: impl IntoIterator<Item = TabRow>) -> impl Iterator<Item = TabRow> {
    rows.into_iter()
        .filter(|row| row.tab_id.starts_with("import-") && row.state != "closed")
}

fn import_destination(url: &str) -> Loc {
    match tabs::video_id_of_url(url) {
        Some(video_id) => match tabs::playlist_context_of_url(url) {
            Some(playlist) => Loc::WatchInPlaylist { video_id, playlist },
            None => Loc::Watch(video_id),
        },
        None => Loc::Yt(url.into()),
    }
}

fn import_watch_ids(rows: &[TabRow]) -> HashSet<String> {
    rows.iter()
        .filter_map(|row| match import_destination(&row.url) {
            Loc::Watch(id) | Loc::WatchInPlaylist { video_id: id, .. } => Some(id),
            _ => None,
        })
        .collect()
}

pub struct StartupTabs {
    restored: tabs::Reconciled,
    next_id: u64,
    imports: Vec<TabRow>,
}

impl StartupTabs {
    fn watch_ids(&self) -> Vec<String> {
        let mut ids = watch_video_ids(&self.restored.tabs);
        ids.extend(import_watch_ids(&self.imports));
        ids
    }
}

/// Protect the restored Watch tabs and pending Watch imports before workers or HTTP start.
pub fn seed_open_videos(core: &Core) -> StartupTabs {
    let rows = core.browsing.tabs().unwrap_or_default();
    let active = core
        .video
        .kv_get("active_tab")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok());
    let (restored, next_id) = tabs::restore_from_rows(&rows, active);
    let imports: Vec<_> = pending_imports(rows).collect();
    let startup = StartupTabs {
        restored,
        next_id,
        imports,
    };
    core.set_open_videos(&startup.watch_ids());
    startup
}

/// Called by helper workers before each request. The blank view has the same
/// persistent store as Browse/sign-in, without navigating or waiting for page JS.
pub fn youtube_cookie_reader(app: AppHandle) -> muninn_core::youtube_session::CookieReader {
    Arc::new(move || {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let handle = app.clone();
        app.run_on_main_thread(move || {
            let result = (|| -> Result<tauri::Webview, &'static str> {
                if let Some(view) = handle.get_webview("youtube-session") {
                    return Ok(view);
                }
                let window = handle.get_window(MAIN).ok_or("main window unavailable")?;
                #[allow(unused_mut)]
                let mut builder = WebviewBuilder::new(
                    "youtube-session",
                    WebviewUrl::External("about:blank".parse().unwrap()),
                );
                #[cfg(target_os = "macos")]
                {
                    builder = builder.data_store_identifier(YT_STORE);
                }
                #[cfg(target_os = "linux")]
                {
                    let dir = handle
                        .path()
                        .app_data_dir()
                        .map_err(|_| "browser store unavailable")?;
                    builder = builder.data_directory(dir.join("webdata-youtube"));
                }
                let view = window
                    .add_child(
                        builder,
                        LogicalPosition::new(0.0, 0.0),
                        LogicalSize::new(1.0, 1.0),
                    )
                    .map_err(|_| "session view unavailable")?;
                view.hide().map_err(|_| "could not hide session view")?;
                Ok(view)
            })();
            let _ = sender.send(result);
        })
        .map_err(|_| muninn_core::Error::other("YouTube session event loop unavailable"))?;
        let view = receiver
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| muninn_core::Error::other("YouTube session read timed out"))?
            .map_err(muninn_core::Error::other)?;
        // Tauri cookie reads must run off the UI thread.
        crate::commands::read_youtube_cookies(&view).map_err(muninn_core::Error::other)
    })
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

enum LoadEffect {
    Watchdog(u64, Url),
    Report(u64, Url, Option<f64>),
}

#[derive(Default)]
pub struct Inner {
    pub tabs: Vec<Tab>,
    startup_watch_ids: HashSet<String>,
    pub active: Option<u64>,
    pub next_id: u64,
    pub rev: u64,
    pub rect: Rect,
    pub native_visible: bool,
    /// Last outside-open revision, retained until the chrome has observed it.
    pub handoff_rev: u64,
    document_serial: u64,
    documents: HashMap<u64, (u64, u64)>,
    pending_navigation: HashMap<u64, u64>,
    early_loads: HashMap<u64, Url>,
    load_attempts: HashMap<u64, u64>,
    confirmed_urls: HashMap<u64, String>,
    view_instances: HashMap<u64, u64>,
    closing_views: HashSet<u64>,
    reopen_views: HashSet<u64>,
}

pub struct Shell {
    pub app: AppHandle,
    pub client: Client,
    pub core: Arc<Core>,
    pub service: Arc<Service>,
    pub inner: Mutex<Inner>,
    pub trust: Mutex<crate::trust::TrustState>,
    channel_action_lock: Mutex<()>,
}

#[derive(Serialize)]
struct TabView {
    id: u64,
    title: String,
    saved_title: Option<String>,
    channel: Option<String>,
    url: String,
    face: Face,
    video_id: Option<String>,
    playlist: Option<tabs::PlaylistContext>,
    state: &'static str,
    /// Cached media state is distinct from browser-view hibernation.
    media_cache: Option<muninn_core::watch::TabMediaCache>,
    live: bool,
    kind: &'static str,
    query: Option<String>,
    can_back: bool,
    can_forward: bool,
    last_active_ms: i64,
}

fn now_ms() -> i64 {
    muninn_core::util::now_ms()
}

impl Shell {
    pub fn new(app: AppHandle, service: Arc<Service>, startup: &StartupTabs) -> Arc<Shell> {
        let core = service.core.clone();
        let client = Client::new(Arc::new(EmbeddedBackend::new(core.clone())));
        let shell = Arc::new(Shell {
            app,
            client,
            core,
            service,
            inner: Mutex::new(Inner {
                next_id: 1,
                // Until the snapshot is installed, any early publication must retain all seeds.
                startup_watch_ids: startup.watch_ids().into_iter().collect(),
                native_visible: true,
                ..Inner::default()
            }),
            trust: Mutex::new(crate::trust::TrustState::default()),
            channel_action_lock: Mutex::new(()),
        });
        let weak = Arc::downgrade(&shell);
        *shell
            .core
            .feed_refresh_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(move |kind| {
            let shell = weak
                .upgrade()
                .ok_or_else(|| muninn_core::Error::other("Muninn is closing"))?;
            let kind = kind.to_string();
            let app = shell.app.clone();
            app.run_on_main_thread(move || shell.refresh_feed(&kind))
                .map_err(|e| muninn_core::Error::other(e.to_string()))
        }));
        shell
    }

    /// Called on a blocking task: JavaScript runs on the native main thread,
    /// and only a sanitized acknowledgement returns from the YouTube origin.
    pub fn unsubscribe_channel(self: &Arc<Self>, channel_id: &str) -> Result<(), String> {
        let _action = self
            .channel_action_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.core.require_online().map_err(|e| e.to_string())?;
        if channel_id.len() != 24
            || !channel_id.starts_with("UC")
            || !channel_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("Invalid channel ID".into());
        }
        let account_key = self
            .core
            .unsubscribe_account(channel_id)
            .map_err(|e| e.to_string())?;
        let page = {
            let inner = self.lock();
            inner
                .tabs
                .iter()
                .filter(|t| t.live && t.yt_url.starts_with("https://www.youtube.com/"))
                .max_by_key(|t| (inner.active == Some(t.id), t.last_active_ms))
                .map(|t| t.id)
        };
        let Some(id) = page else {
            return Err("Open YouTube in Browse and sign in before unsubscribing.".into());
        };
        let view = self
            .native_view(id)
            .ok_or("YouTube page is no longer open")?;
        let nonce = muninn_core::util::random_token();
        let key = serde_json::to_string(&nonce).map_err(|e| e.to_string())?;
        let channel = serde_json::to_string(channel_id).map_err(|e| e.to_string())?;
        let account = serde_json::to_string(&account_key).map_err(|e| e.to_string())?;
        let script=format!("{};window.__muninnChannelResult={{key:{key},pending:true}};window.__muninnUnsubscribe(window,{channel},{account}).then(()=>{{window.__muninnChannelResult={{key:{key},ok:true}};}},e=>{{window.__muninnChannelResult={{key:{key},error:String(e.message||'YouTube unsubscribe failed')}};}});", include_str!("../channel-action.js"));
        view.eval(script).map_err(|e| e.to_string())?;
        let outcome = (|| {
            for _ in 0..50 {
                self.core.require_online().map_err(|e| e.to_string())?;
                std::thread::sleep(Duration::from_millis(500));
                let (tx, rx) = std::sync::mpsc::channel();
                view.eval_with_callback("window.__muninnChannelResult || null", move |value| {
                    let _ = tx.send(value);
                })
                .map_err(|e| e.to_string())?;
                let value = rx.recv_timeout(Duration::from_secs(2)).map_err(|_| {
                    "YouTube did not respond. Refresh subscriptions to check its state."
                })?;
                let result: Value =
                    serde_json::from_str(&value).map_err(|_| "Invalid response from YouTube")?;
                if result["key"].as_str() != Some(&nonce) {
                    return Err("YouTube page changed during unsubscribe".into());
                }
                if let Some(error) = result["error"].as_str() {
                    return Err(error.to_string());
                }
                if result["ok"] == true {
                    self.core
                        .confirm_channel_unsubscribed(channel_id, &account_key)
                        .map_err(|e| e.to_string())?;
                    return Ok(());
                }
            }
            Err(
                "YouTube did not confirm unsubscribe. Refresh subscriptions before retrying."
                    .into(),
            )
        })();
        let _ = view.eval(format!(
            "if(window.__muninnChannelResult?.key==={key})delete window.__muninnChannelResult;"
        ));
        outcome
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(inner: &mut Inner) {
        inner.rev += 1;
    }

    // --- state for the chrome -----------------------------------------------------------------

    pub fn tabs_state(&self) -> Value {
        let settings = self.core.video.settings();
        let inner = self.lock();
        let video_ids = watch_video_ids(&inner.tabs);
        let media = self.core.tab_media_caches(&video_ids).unwrap_or_default();
        let tabs: Vec<TabView> = inner
            .tabs
            .iter()
            .map(|t| {
                let (_, query) = t.kind();
                let state = if t.face() == Face::Watch {
                    // The watch player has no browser webview; it is not a hibernated tab.
                    "watch"
                } else if t.restoring {
                    "restoring"
                } else if !t.live {
                    "sleeping"
                } else if t.loading {
                    "loading"
                } else {
                    "live"
                };
                let meta = if t.face() == Face::Watch {
                    t.video_id.as_deref().and_then(|v| {
                        self.core
                            .content
                            .get_json(muninn_core::content::KIND_META, v, self.core.now())
                            .ok()
                            .flatten()
                    })
                } else {
                    None
                };
                let title = match t.face() {
                    Face::Watch => meta
                        .as_ref()
                        .and_then(|m| m["title"].as_str())
                        .map(str::trim)
                        .unwrap_or_default()
                        .to_owned(),
                    Face::Yt if t.title.is_empty() => youtube_tab_label(&t.url()),
                    Face::Yt => t.title.clone(),
                };
                TabView {
                    id: t.id,
                    title,
                    channel: meta
                        .as_ref()
                        .and_then(|m| m["channel"].as_str())
                        .map(str::to_owned),
                    saved_title: (t.face() == Face::Watch && !t.title.trim().is_empty())
                        .then(|| t.title.trim().to_owned()),
                    url: t.shown_url(),
                    face: t.face(),
                    video_id: t.video_id.clone(),
                    playlist: t.playlist.clone(),
                    state,
                    media_cache: if t.face() == Face::Watch {
                        t.video_id.as_deref().and_then(|id| media.get(id).cloned())
                    } else {
                        None
                    },
                    live: t.live && !t.restoring,
                    kind: t.kind_str(),
                    query,
                    can_back: t.can_back(),
                    can_forward: t.can_forward(),
                    last_active_ms: t.last_active_ms,
                }
            })
            .collect();
        json!({"rev": inner.rev, "active": inner.active, "handoff_rev": inner.handoff_rev, "auto_hibernate_tabs": settings.auto_hibernate_tabs, "warm_tabs": settings.warm_tabs, "hibernate_after_secs": settings.hibernate_after_secs, "tabs": tabs})
    }

    // Call while holding the shell lock so concurrent tab mutations cannot publish out of order.
    fn publish_open_videos(&self, inner: &Inner) {
        let mut ids = watch_video_ids(&inner.tabs);
        ids.extend(inner.startup_watch_ids.iter().cloned());
        self.core.set_open_videos(&ids);
    }

    // --- persistence ---------------------------------------------------------------------------

    fn persist(&self, tab: &Tab, state: &str) {
        let position = tab
            .video_id
            .as_deref()
            .and_then(|v| self.core.content.get_progress(v).ok().flatten())
            .map(|p| p.position_seconds);
        let _ = self.core.ingest_tab(TabIngest {
            tab_id: tab.id.to_string(),
            url: tab.url(),
            title: Some(tab.title.clone()).filter(|t| !t.is_empty()),
            video_id: if tab.face() == Face::Watch {
                tab.video_id.clone()
            } else {
                None
            },
            scroll_y: Some(tab.scroll_y),
            position_seconds: position,
            duration_seconds: None,
            watch_height: None,
            state: state.into(),
            ts: None,
        });
    }

    /// Restores the tab list from the browsing DB (all tabs start asleep). Tabs that show
    /// the same destination are collapsed to one and the duplicates leave the DB.
    pub fn restore_tabs(self: &Arc<Self>, startup: StartupTabs) {
        let StartupTabs {
            restored,
            next_id,
            imports,
        } = startup;
        let active_id = restored.active;
        let kept: Vec<Tab> = {
            let mut inner = self.lock();
            inner.next_id = inner.next_id.max(next_id);
            inner.tabs = restored.tabs;
            inner.startup_watch_ids = import_watch_ids(&imports);
            self.publish_open_videos(&inner);
            Self::bump(&mut inner);
            inner.tabs.clone()
        };
        for id in &restored.removed {
            let _ = self.core.browsing.upsert_tab(
                &TabIngest {
                    tab_id: id.to_string(),
                    state: "closed".into(),
                    ..Default::default()
                },
                now_ms(),
            );
        }
        for tab in kept.iter().filter(|t| restored.merged.contains(&t.id)) {
            self.persist(tab, "hidden");
        }
        if !restored.removed.is_empty() {
            self.core.log_event(
                "info",
                "tab.restore.deduplicated",
                json!({"removed": restored.removed.len()}),
            );
        }
        self.adopt_import_rows(imports);
        let first = {
            let mut inner = self.lock();
            inner.startup_watch_ids.clear();
            self.publish_open_videos(&inner);
            active_id
                .filter(|a| inner.tabs.iter().any(|t| t.id == *a))
                .or_else(|| inner.tabs.first().map(|t| t.id))
        };
        match first {
            Some(id) => self.activate(id),
            None => {
                self.new_tab(None);
            }
        }
    }

    // --- tab operations --------------------------------------------------------------------------

    /// The one way to open a destination: finds the tab already showing it (sleeping tabs
    /// included) or allocates one, inside a single critical section so concurrent requests
    /// yield one tab. An existing tab is left exactly as it is (playback, scroll, history).
    /// Returns the id and whether it was created.
    fn find_or_open(&self, loc: Loc) -> (u64, bool) {
        let mut inner = self.lock();
        let inner = &mut *inner;
        let opened = tabs::find_or_open(&mut inner.tabs, &mut inner.next_id, loc, now_ms());
        if let tabs::Opened::Created(id) = opened {
            // Created and shown right away: nothing to restore for a new tab.
            if let Some(t) = inner.tabs.iter_mut().find(|t| t.id == id) {
                t.restoring = false;
            }
            self.publish_open_videos(inner);
            Self::bump(inner);
        }
        (opened.id(), matches!(opened, tabs::Opened::Created(_)))
    }

    /// Opens a destination by find-or-open. `background` never takes the focus.
    fn open_dest(self: &Arc<Self>, loc: Loc, background: bool) -> u64 {
        let (id, created) = self.find_or_open(loc.clone());
        if background {
            if created {
                if let Some(t) = self.lock().tabs.iter().find(|t| t.id == id).cloned() {
                    self.persist(&t, "hidden");
                }
                // This explicit user intent acquires a device-local copy without
                // activating the tab, creating a webview, or reporting a play.
                // Native cookie reads must not block the main thread.
                let client = self.client.clone();
                let core = self.core.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if let Err(error) = client.prepare_background(&loc, created) {
                        core.log_event(
                            "warn",
                            "tab.background.acquire",
                            json!({"error":error.to_string()}),
                        );
                    }
                });
            }
        } else {
            self.activate(id);
        }
        id
    }

    /// Load through the existing persistent YouTube session without switching away
    /// from the feed page or the video playing in picture-in-picture.
    fn refresh_feed(self: &Arc<Self>, kind: &str) {
        if self.core.is_offline() {
            return;
        }
        let url = match kind {
            "channels" => "https://www.youtube.com/feed/channels",
            "subscriptions" => "https://www.youtube.com/feed/subscriptions",
            _ => HOME_URL,
        };
        let (id, _) = self.find_or_open(Loc::Yt(url.into()));
        {
            let mut inner = self.lock();
            if let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == id) {
                tab.loading = true;
                tab.last_active_ms = now_ms();
            }
            Self::bump(&mut inner);
        }
        self.reload_browse(id, false);
        if let Some(tab) = self.lock().tabs.iter().find(|t| t.id == id).cloned() {
            self.persist(&tab, "hidden");
        }
        self.sync_native();
    }

    /// Opens a destination in a tab: the existing tab for it when there is one (activated),
    /// else a new one. A new blank tab is the Home destination.
    pub fn new_tab(self: &Arc<Self>, url: Option<&str>) -> u64 {
        self.core
            .log_event("info", "tab.new", json!({"has_url":url.is_some()}));
        let loc = match url.map(classify_input) {
            Some(Input::Video(v)) => Loc::Watch(v),
            Some(Input::VideoInPlaylist { video_id, playlist }) => {
                Loc::WatchInPlaylist { video_id, playlist }
            }
            Some(Input::Yt(u)) => Loc::Yt(u),
            Some(Input::Search(q)) => Loc::Yt(tabs::search_url(&q)),
            Some(Input::External(u)) => {
                let _ = crate::commands::open_in_browser(&u);
                Loc::Yt(HOME_URL.into())
            }
            None => Loc::Yt(HOME_URL.into()),
        };
        self.open_dest(loc, false)
    }

    /// The chrome may still show Library/Settings, or may not have loaded yet.
    /// Retain the focus request in polled state instead of a one-shot JS event.
    pub fn open_from_link(self: &Arc<Self>, target: &Url) {
        let id = self.new_tab(Some(target.as_str()));
        let mut inner = self.lock();
        Self::bump(&mut inner);
        inner.handoff_rev = inner.rev;
        self.core
            .log_event("info", "app.link.opened", json!({"tab_id": id}));
    }

    pub fn activate(self: &Arc<Self>, id: u64) {
        let need_view = {
            let mut inner = self.lock();
            let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == id) else {
                return;
            };
            tab.last_active_ms = now_ms();
            let need = tab.face() == Face::Yt && !tab.live;
            if need {
                tab.restoring = tab.scroll_y > 0.0 || !tab.title.is_empty();
                tab.loading = true;
            }
            inner.active = Some(id);
            Self::bump(&mut inner);
            need
        };
        let _ = self.core.video.kv_put("active_tab", &id.to_string());
        if need_view {
            self.create_view(id);
        }
        self.sync_native();
        if let Some(t) = self.lock().tabs.iter().find(|t| t.id == id).cloned() {
            self.persist(&t, "open");
        }
    }

    pub fn close_tab(self: &Arc<Self>, id: u64) {
        self.close_tab_selecting(id, None);
    }

    pub fn close_tab_selecting(self: &Arc<Self>, id: u64, successor: Option<u64>) {
        let organization = self.core.organization();
        let (removed, next, instance) = {
            let mut inner = self.lock();
            let visible_successor = if inner.active == Some(id) {
                let mut ordered: Vec<_> = inner
                    .tabs
                    .iter()
                    .enumerate()
                    .filter_map(|(index, tab)| {
                        let key = tab.id.to_string();
                        let group = organization
                            .tab_groups
                            .iter()
                            .find(|(_, group)| group.tab_ids.contains(&key));
                        if tab.id != id && group.is_some_and(|(_, group)| group.collapsed) {
                            return None;
                        }
                        let (name, ids) = match group {
                            Some((name, group)) => (name.as_str(), &group.tab_ids),
                            None => ("", &organization.tab_order),
                        };
                        let rank = ids.iter().position(|candidate| candidate == &key);
                        Some(((name, rank.is_none(), rank.unwrap_or(index)), tab.id))
                    })
                    .collect();
                // Match the sidebar's UTF-16 string ordering, independent of locale.
                ordered.sort_by(|a, b| {
                    let ((a_name, a_unranked, a_rank), _) = a;
                    let ((b_name, b_unranked, b_rank), _) = b;
                    a_name
                        .encode_utf16()
                        .cmp(b_name.encode_utf16())
                        .then_with(|| (a_unranked, a_rank).cmp(&(b_unranked, b_rank)))
                });
                let hint = successor
                    .filter(|hint| *hint != id && ordered.iter().any(|row| row.1 == *hint));
                hint.or_else(|| {
                    let pos = ordered.iter().position(|row| row.1 == id)?;
                    let previous = pos.checked_sub(1).and_then(|prev| ordered.get(prev));
                    ordered.get(pos + 1).or(previous).map(|row| row.1)
                })
            } else {
                None
            };
            let instance = inner.view_instances.remove(&id);
            inner.early_loads.remove(&id);
            inner.load_attempts.remove(&id);
            inner.documents.remove(&id);
            inner.pending_navigation.remove(&id);
            inner.confirmed_urls.remove(&id);
            inner.reopen_views.remove(&id);
            let pos = inner.tabs.iter().position(|t| t.id == id);
            let removed = pos.map(|p| inner.tabs.remove(p));
            let next = if inner.active == Some(id) {
                let n = visible_successor.or_else(|| {
                    pos.and_then(|p| {
                        inner
                            .tabs
                            .get(p)
                            .or_else(|| inner.tabs.get(p.saturating_sub(1)))
                            .map(|t| t.id)
                    })
                });
                inner.active = n;
                n
            } else {
                None
            };
            Self::bump(&mut inner);
            self.publish_open_videos(&inner);
            (removed, next, instance)
        };
        if let Some(wv) = instance.and_then(|instance| self.app.get_webview(&label(id, instance))) {
            Self::close_view(&wv);
        }
        if let Some(t) = removed {
            self.persist(&t, "closed");
        }
        match next {
            Some(n) => self.activate(n),
            None => {
                if self.lock().tabs.is_empty() {
                    self.new_tab(None);
                }
            }
        }
    }

    /// A video is opened from `tab_id`. From a browsing page (or in the background) it gets
    /// its own player tab; a player tab navigating to another video changes in place.
    /// Either way a video already open in another tab is reused instead of duplicated: that
    /// tab is focused (unless `background`) and playback in it is not touched. The tab that
    /// asked stays where it was.
    pub fn open_video(self: &Arc<Self>, tab_id: u64, video_id: &str, background: bool) {
        self.open_video_loc(tab_id, Loc::Watch(video_id.to_string()), background);
    }

    pub fn open_video_loc(self: &Arc<Self>, tab_id: u64, loc: Loc, background: bool) {
        let video_id = match &loc {
            Loc::Watch(v) | Loc::WatchInPlaylist { video_id: v, .. } => v.clone(),
            _ => return,
        };
        let browsing = self
            .lock()
            .tabs
            .iter()
            .any(|tab| tab.id == tab_id && tab.face() == Face::Yt);
        if background || browsing {
            self.open_dest(loc.clone(), background);
            return;
        }
        let key = tabs::loc_key(&loc);
        let other = {
            let mut inner = self.lock();
            let other = tabs::find_by_dest(&inner.tabs, &key, Some(tab_id));
            if other.is_none() {
                let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == tab_id) else {
                    return;
                };
                if let Loc::WatchInPlaylist { playlist, .. } = &loc {
                    tab.playlist = Some(playlist.clone());
                }
                tab.open_video(&video_id);
                self.publish_open_videos(&inner);
                Self::bump(&mut inner);
            }
            other
        };
        if let Some(other) = other {
            self.activate(other);
            return;
        }
        self.activate(tab_id);
        // The page behind the player can rest: hide it now (it keeps its state while warm).
        self.sync_native();
    }

    pub fn go(self: &Arc<Self>, tab_id: u64, input: &str) {
        match classify_input(input) {
            Input::Video(v) => self.open_video(tab_id, &v, false),
            Input::VideoInPlaylist { video_id, playlist } => {
                self.open_video_loc(tab_id, Loc::WatchInPlaylist { video_id, playlist }, false)
            }
            Input::External(u) => {
                let _ = crate::commands::open_in_browser(&u);
            }
            Input::Yt(url) => self.go_yt(tab_id, &url),
            Input::Search(q) => self.go_yt(tab_id, &tabs::search_url(&q)),
        }
    }

    fn go_yt(self: &Arc<Self>, tab_id: u64, url: &str) {
        let key = tabs::loc_key(&Loc::Yt(url.to_string()));
        let instance = {
            let mut inner = self.lock();
            let other = tabs::find_by_dest(&inner.tabs, &key, Some(tab_id));
            if let Some(other) = other {
                // Already open elsewhere: show that tab, leave this one where it is.
                drop(inner);
                self.activate(other);
                return;
            }
            let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == tab_id) else {
                return;
            };
            tab.go_yt(url);
            tab.scroll_y = 0.0;
            tab.loading = true;
            tab.restoring = false;
            let live = tab.live;
            self.publish_open_videos(&inner);
            Self::bump(&mut inner);
            let instance = inner.view_instances.get(&tab_id).copied().filter(|_| live);
            Self::reserve_navigation(&mut inner, tab_id, instance)
        };
        self.navigate_for_move(tab_id, instance);
        self.activate(tab_id);
    }

    pub fn back(self: &Arc<Self>, tab_id: u64) {
        let (mv, other) = {
            let mut inner = self.lock();
            let other = inner
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.peek_back())
                .and_then(|l| tabs::find_by_dest(&inner.tabs, &tabs::loc_key(l), Some(tab_id)));
            let instance = inner.view_instances.get(&tab_id).copied();
            let confirmed = inner.confirmed_urls.get(&tab_id).cloned();
            let mv = if other.is_some() {
                None
            } else {
                inner
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == tab_id)
                    .and_then(|t| Self::history_move(t, true, instance, confirmed.as_deref()))
            };
            if mv.is_some() {
                self.publish_open_videos(&inner);
            }
            let mv = mv.map(|navigation| Self::reserve_navigation(&mut inner, tab_id, navigation));
            Self::bump(&mut inner);
            (mv, other)
        };
        if let Some(other) = other {
            // The destination is open in another tab: show that one instead of duplicating it.
            self.activate(other);
        } else if let Some(navigation) = mv {
            self.navigate_for_move(tab_id, navigation);
            self.activate(tab_id);
        }
    }

    pub fn forward(self: &Arc<Self>, tab_id: u64) {
        let (mv, other) = {
            let mut inner = self.lock();
            let other = inner
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.peek_forward())
                .and_then(|l| tabs::find_by_dest(&inner.tabs, &tabs::loc_key(l), Some(tab_id)));
            let instance = inner.view_instances.get(&tab_id).copied();
            let confirmed = inner.confirmed_urls.get(&tab_id).cloned();
            let mv = if other.is_some() {
                None
            } else {
                inner
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == tab_id)
                    .and_then(|t| Self::history_move(t, false, instance, confirmed.as_deref()))
            };
            if mv.is_some() {
                self.publish_open_videos(&inner);
            }
            let mv = mv.map(|navigation| Self::reserve_navigation(&mut inner, tab_id, navigation));
            Self::bump(&mut inner);
            (mv, other)
        };
        if let Some(other) = other {
            // The destination is open in another tab: show that one instead of duplicating it.
            self.activate(other);
        } else if let Some(navigation) = mv {
            self.navigate_for_move(tab_id, navigation);
            self.activate(tab_id);
        }
    }

    fn history_move(
        tab: &mut Tab,
        back: bool,
        instance: Option<u64>,
        confirmed: Option<&str>,
    ) -> Option<Option<u64>> {
        let hidden_browse_url = (tab.face() == Face::Watch).then(|| tab.yt_url.clone());
        let mv = if back { tab.back()? } else { tab.forward()? };
        if let (Some(old), Loc::Yt(destination)) = (hidden_browse_url, tab.loc()) {
            if tabs::normalize_page_url(&old) != tabs::normalize_page_url(destination) {
                tab.scroll_y = 0.0;
            }
        }
        Some(Self::absolute_move(tab, mv, instance, confirmed))
    }

    // Relative browser history commands cannot safely be coalesced: a skipped
    // Back would change what the next Back means. Use the logical destination.
    fn absolute_move(
        tab: &mut Tab,
        mv: Move,
        instance: Option<u64>,
        confirmed: Option<&str>,
    ) -> Option<u64> {
        if !matches!(
            mv,
            Move::HistoryBack | Move::HistoryForward | Move::Navigate(_) | Move::ShowYt
        ) {
            return None;
        }
        let Loc::Yt(url) = tab.loc().clone() else {
            return None;
        };
        if matches!(mv, Move::ShowYt | Move::Navigate(_)) && confirmed == Some(url.as_str()) {
            return None;
        }
        tab.yt_url.clone_from(&url);
        tab.native_depth = 0;
        tab.native_fwd = 0;
        instance.filter(|_| tab.live)
    }

    fn reserve_navigation(
        inner: &mut Inner,
        tab_id: u64,
        navigation: Option<u64>,
    ) -> Option<(u64, u64)> {
        let instance = navigation?;
        inner.document_serial += 1;
        let token = inner.document_serial;
        inner.documents.remove(&tab_id);
        inner.confirmed_urls.remove(&tab_id);
        inner.pending_navigation.insert(tab_id, token);
        Some((instance, token))
    }

    // Tauri does not expose a navigation identity in load callbacks. Replace
    // the child for explicit moves so even same-URL loads have distinct owners.
    fn navigate_for_move(self: &Arc<Self>, tab_id: u64, navigation: Option<(u64, u64)>) {
        self.replace_view(tab_id, navigation, None);
    }

    fn replace_view(
        self: &Arc<Self>,
        tab_id: u64,
        navigation: Option<(u64, u64)>,
        reload_target: Option<(String, Url)>,
    ) {
        let Some((instance, token)) = navigation else {
            return;
        };
        let shell = self.clone();
        if let Err(error) = self.app.run_on_main_thread(move || {
            let view = {
                let mut inner = shell.lock();
                if inner.view_instances.get(&tab_id) != Some(&instance)
                    || inner.pending_navigation.get(&tab_id) != Some(&token)
                {
                    return;
                }
                let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == tab_id && t.live) else {
                    return;
                };
                tab.live = false;
                tab.loading = tab.face() == Face::Yt;
                tab.restoring = tab.loading && tab.scroll_y > 0.0;
                inner.pending_navigation.remove(&tab_id);
                inner.view_instances.remove(&tab_id);
                inner.load_attempts.remove(&tab_id);
                inner.closing_views.insert(tab_id);
                Self::bump(&mut inner);
                shell.app.get_webview(&label(tab_id, instance))
            };
            if let Some(view) = view {
                Self::close_view(&view);
            }
            {
                let mut inner = shell.lock();
                inner.closing_views.remove(&tab_id);
                inner.reopen_views.remove(&tab_id);
            }
            shell.create_view_at(tab_id, reload_target);
            shell.sync_native();
        }) {
            eprintln!("muninn: could not schedule navigation for tab {tab_id}: {error}");
            let mut inner = self.lock();
            if inner.pending_navigation.get(&tab_id) == Some(&token) {
                // Keep the outgoing view quarantined until Reload can retry.
                if let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.loading = false;
                    tab.restoring = false;
                }
                Self::bump(&mut inner);
            }
        }
    }

    fn reload_browse(self: &Arc<Self>, id: u64, displayed: bool) {
        let (navigation, target) = {
            let mut inner = self.lock();
            let Some(tab) = inner
                .tabs
                .iter()
                .find(|t| t.id == id && t.face() == Face::Yt)
            else {
                return;
            };
            let instance = inner.view_instances.get(&id).copied().filter(|_| tab.live);
            let target = match (displayed, tab.loc(), tab.other_url.as_deref()) {
                (true, Loc::Yt(logical), Some(external)) => external
                    .parse::<Url>()
                    .ok()
                    .filter(|url| matches!(url.scheme(), "http" | "https"))
                    .map(|url| (logical.clone(), url)),
                _ => None,
            };
            (Self::reserve_navigation(&mut inner, id, instance), target)
        };
        if navigation.is_some() {
            self.replace_view(id, navigation, target);
        } else {
            self.create_view(id);
            self.sync_native();
        }
    }

    pub fn reload(self: &Arc<Self>, tab_id: u64) {
        let live_browse = self
            .lock()
            .tabs
            .iter()
            .any(|t| t.id == tab_id && t.face() == Face::Yt && t.live);
        if live_browse {
            self.reload_browse(tab_id, true);
        } else {
            self.activate(tab_id);
        }
    }

    // --- page reports ----------------------------------------------------------------------------------

    pub fn page_state(
        self: &Arc<Self>,
        tab_id: u64,
        instance: u64,
        generation: u64,
        sequence: u64,
        url: &str,
        title: &str,
        scroll_y: f64,
        scroll_restore_pending: bool,
    ) -> bool {
        let Ok(parsed) = url.parse::<Url>() else {
            return false;
        };
        if !parsed.host_str().is_some_and(tabs::is_youtube_host) {
            return false;
        }
        // The scroll position of a tab whose view is hidden behind the player is still worth keeping.
        let bounce = {
            let mut inner = self.lock();
            if inner.view_instances.get(&tab_id) != Some(&instance) {
                return false;
            }
            let Some((current, last)) = inner.documents.get_mut(&tab_id) else {
                return false;
            };
            if *current != generation || sequence <= *last {
                return false;
            }
            *last = sequence;
            Self::bump(&mut inner);
            let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == tab_id && t.live) else {
                return false;
            };
            if tab.suppress_report(url) {
                return false;
            }
            let previous = tab.clone();
            let moved = tab.yt_reported(url);
            if moved {
                tab.scroll_y = 0.0;
            } else if !tab.restoring && !scroll_restore_pending {
                // While waking up the saved position must survive the new page's first reports.
                tab.scroll_y = scroll_y;
            }
            let clean = title.trim_end_matches(" - YouTube").trim().to_string();
            if tab.face() == Face::Yt && !clean.is_empty() {
                tab.title = clean;
            }
            let tab = tab.clone();
            let duplicate_of = if moved {
                tabs::find_by_dest(&inner.tabs, &tab.dest_key(), Some(tab_id))
            } else {
                None
            };
            // Keep the accepted snapshot ordered with subsequent tab mutations.
            if let Some(keep) = duplicate_of {
                // Do not automatically reload the original destination: if it
                // redirects here, that creates another duplicate and steals focus.
                let tab = inner.tabs.iter_mut().find(|t| t.id == tab_id).unwrap();
                *tab = previous;
                tab.live = false;
                tab.loading = false;
                tab.restoring = false;
                tab.other_url = None;
                let tab = tab.clone();
                inner.view_instances.remove(&tab_id);
                inner.documents.remove(&tab_id);
                inner.pending_navigation.remove(&tab_id);
                inner.confirmed_urls.remove(&tab_id);
                inner.load_attempts.remove(&tab_id);
                inner.early_loads.remove(&tab_id);
                self.persist(&tab, "hidden");
                Some(keep)
            } else {
                inner.confirmed_urls.insert(tab_id, url.to_string());
                self.persist(&tab, "open");
                None
            }
        };
        if let Some(keep) = bounce {
            if let Some(view) = self.app.get_webview(&label(tab_id, instance)) {
                Self::close_view(&view);
            }
            self.activate(keep);
            return false;
        }
        true
    }

    fn page_loaded(self: &Arc<Self>, tab_id: u64, instance: u64, url: &Url, restore_url: &Url) {
        let effect = {
            let mut inner = self.lock();
            if inner.view_instances.get(&tab_id) != Some(&instance)
                || inner.pending_navigation.contains_key(&tab_id)
            {
                return;
            }
            if inner.tabs.iter().any(|t| t.id == tab_id && !t.live) {
                inner.early_loads.insert(tab_id, url.clone());
                return;
            }
            Self::apply_load(&mut inner, tab_id, url, restore_url, false)
        };
        self.finish_load_event(tab_id, instance, effect);
    }

    fn apply_load(
        inner: &mut Inner,
        id: u64,
        url: &Url,
        restore_url: &Url,
        finished: bool,
    ) -> Option<LoadEffect> {
        let tab = inner.tabs.iter_mut().find(|t| t.id == id)?;
        let outside = !url.host_str().is_some_and(tabs::is_youtube_host);
        tab.other_url = outside.then(|| url.to_string());
        tab.loading = !finished;
        let scroll =
            (finished && !outside && tab.restoring && url == restore_url && tab.scroll_y > 0.0)
                .then_some(tab.scroll_y);
        inner.document_serial += 1;
        let serial = inner.document_serial;
        let effect = if finished {
            tab.restoring = false;
            inner.load_attempts.remove(&id);
            inner.documents.insert(id, (serial, 0));
            inner.confirmed_urls.remove(&id);
            LoadEffect::Report(serial, url.clone(), scroll)
        } else {
            inner.documents.remove(&id);
            inner.confirmed_urls.remove(&id);
            inner.load_attempts.insert(id, serial);
            LoadEffect::Watchdog(serial, restore_url.clone())
        };
        Self::bump(inner);
        Some(effect)
    }

    fn finish_load_event(self: &Arc<Self>, id: u64, instance: u64, effect: Option<LoadEffect>) {
        if let Some(LoadEffect::Watchdog(attempt, restore_url)) = effect {
            self.expire_load(id, instance, attempt);
            let weak = Arc::downgrade(self);
            std::thread::spawn(move || {
                for _ in 0..60 {
                    std::thread::sleep(Duration::from_millis(450));
                    let Some(shell) = weak.upgrade() else { return };
                    if !Self::current_attempt(&shell.lock(), id, instance, attempt) {
                        return;
                    }
                    let app = shell.app.clone();
                    let restore_url = restore_url.clone();
                    let _ = app.run_on_main_thread(move || {
                        shell.probe_document(id, instance, attempt, &restore_url);
                    });
                }
            });
        }
    }

    fn current_attempt(inner: &Inner, id: u64, instance: u64, attempt: u64) -> bool {
        inner.view_instances.get(&id) == Some(&instance)
            && inner.load_attempts.get(&id) == Some(&attempt)
            && !inner.pending_navigation.contains_key(&id)
    }

    fn probe_document(self: &Arc<Self>, id: u64, instance: u64, attempt: u64, restore_url: &Url) {
        if !Self::current_attempt(&self.lock(), id, instance, attempt) {
            return;
        }
        let Some(view) = self.app.get_webview(&label(id, instance)) else {
            return;
        };
        let shell = self.clone();
        let view_for_result = view.clone();
        let restore_url = restore_url.clone();
        let _ = view.eval_with_callback(
            "({state:document.readyState,url:location.href,nonce:window.__muninnDocumentNonce?.()})",
            move |result| {
                let Ok(probe) = serde_json::from_str::<Value>(&result) else {
                    return;
                };
                if probe["state"].as_str() != Some("complete") {
                    return;
                }
                let Some(url) = probe["url"].as_str().and_then(|s| s.parse::<Url>().ok()) else {
                    return;
                };
                if !matches!(url.scheme(), "http" | "https") {
                    return;
                }
                let nonce = probe["nonce"].as_str().filter(|s| !s.is_empty());
                let youtube = url.host_str().is_some_and(tabs::is_youtube_host);
                if youtube && nonce.is_none() {
                    return;
                }
                let effect = {
                    let mut inner = shell.lock();
                    if !Self::current_attempt(&inner, id, instance, attempt) {
                        return;
                    }
                    Self::apply_load(&mut inner, id, &url, &restore_url, true)
                };
                if let (true, Some(nonce), Some(LoadEffect::Report(serial, url, scroll))) =
                    (youtube, nonce, effect)
                {
                    let nonce = json!(nonce);
                    let href = json!(url.as_str());
                    let y = json!(scroll);
                    let handoff = shell.clone();
                    let view_for_result = view_for_result.clone();
                    let _ = shell.app.run_on_main_thread(move || {
                        {
                            let inner = handoff.lock();
                            if inner.view_instances.get(&id) != Some(&instance)
                                || inner.documents.get(&id).map(|(generation, _)| *generation)
                                    != Some(serial)
                            {
                                return;
                            }
                        }
                        let _ = view_for_result.eval(format!(
                            "window.__muninnReportDocument?.({serial}, {href}, {y}, {nonce});"
                        ));
                    });
                }
                shell.sync_native();
            },
        );
    }

    // Wry does not forward native cancellation/failure with the load identity.
    // Retire a timed-out child without touching its saved scroll; Reload can retry.
    fn expire_load(self: &Arc<Self>, id: u64, instance: u64, attempt: u64) {
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(30));
            let Some(shell) = weak.upgrade() else { return };
            let app = shell.app.clone();
            let _ = app.run_on_main_thread(move || {
                let retired = {
                    let mut inner = shell.lock();
                    Self::retire_expired_load(&mut inner, id, instance, attempt)
                };
                if retired {
                    if let Some(view) = shell.app.get_webview(&label(id, instance)) {
                        Self::close_view(&view);
                    }
                    shell.sync_native();
                }
            });
        });
    }

    fn retire_expired_load(inner: &mut Inner, id: u64, instance: u64, attempt: u64) -> bool {
        if inner.view_instances.get(&id) != Some(&instance)
            || inner.load_attempts.get(&id) != Some(&attempt)
            || inner.pending_navigation.contains_key(&id)
        {
            return false;
        }
        let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == id && t.live) else {
            return false;
        };
        tab.live = false;
        tab.loading = false;
        tab.restoring = false;
        inner.load_attempts.remove(&id);
        inner.view_instances.remove(&id);
        inner.documents.remove(&id);
        inner.confirmed_urls.remove(&id);
        Self::bump(inner);
        true
    }

    // --- layout ------------------------------------------------------------------------------------------

    pub fn set_rect(self: &Arc<Self>, rect: Rect) {
        self.lock().rect = rect;
        self.sync_native();
    }

    pub fn set_viewport_rect(
        self: &Arc<Self>,
        rect: Rect,
        width: Option<f64>,
        height: Option<f64>,
    ) {
        // One mapping (see geometry.rs): the chrome web view's own logical size over its CSS
        // viewport gives a single uniform scale; the window's inner size is not used because
        // it can include the title bar. The origin is the chrome web view's real position
        // (logical points, same scale factor as size()); if it cannot be read, fall back to (0,0).
        let chrome = self.app.get_webview(CHROME).and_then(|c| {
            let scale = c.window().scale_factor().ok()?;
            let size = c.size().ok()?.to_logical::<f64>(scale);
            let (x, y) = match c.position() {
                Ok(p) => {
                    let l = p.to_logical::<f64>(scale);
                    (l.x, l.y)
                }
                Err(e) => {
                    eprintln!(
                        "muninn: could not read the chrome web view position, using (0,0): {e}"
                    );
                    (0.0, 0.0)
                }
            };
            Some(crate::geometry::Bounds {
                x,
                y,
                w: size.width,
                h: size.height,
            })
        });
        let Some(m) = crate::geometry::map_viewport_rect(
            crate::geometry::Bounds {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
            },
            width,
            height,
            chrome,
        ) else {
            return;
        };
        let next = Rect {
            x: m.rect.x,
            y: m.rect.y,
            w: m.rect.w,
            h: m.rect.h,
        };
        self.core.log_event("info","webview.layout",json!({"x":next.x,"y":next.y,"w":next.w,"h":next.h,"css_x":rect.x,"css_y":rect.y,"css_w":rect.w,"css_h":rect.h,"scale":m.scale,"clamped":m.clamped,"chrome_x":chrome.map(|c|c.x),"chrome_y":chrome.map(|c|c.y),"chrome_w":chrome.map(|c|c.w),"chrome_h":chrome.map(|c|c.h),"viewport_width":width,"viewport_height":height}));
        self.set_rect(next);
    }

    pub fn set_native_visible(self: &Arc<Self>, visible: bool) {
        self.lock().native_visible = visible;
        self.sync_native();
    }

    /// Shows the active tab's web view over the content area, hides all others.
    pub fn sync_native(self: &Arc<Self>) {
        let online = !self.core.is_offline();
        let (plan, rect) = {
            let inner = self.lock();
            let plan: Vec<(u64, u64, bool)> = inner
                .tabs
                .iter()
                .filter(|t| t.live)
                .filter_map(|t| {
                    let instance = *inner.view_instances.get(&t.id)?;
                    Some((
                        t.id,
                        instance,
                        online
                            && !inner.pending_navigation.contains_key(&t.id)
                            && inner.active == Some(t.id)
                            && t.face() == Face::Yt
                            && !t.restoring
                            && inner.native_visible,
                    ))
                })
                .collect();
            (plan, inner.rect)
        };
        for (id, instance, visible) in plan {
            let Some(wv) = self.app.get_webview(&label(id, instance)) else {
                continue;
            };
            #[cfg(target_os = "linux")]
            {
                crate::linux_overlay::place(
                    &wv,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    visible && rect.w > 1.0 && rect.h > 1.0,
                );
                continue;
            }
            #[allow(unreachable_code)]
            if visible && rect.w > 1.0 && rect.h > 1.0 {
                // One bounds update: separate async position/size updates can overwrite each other.
                if wv
                    .set_bounds(tauri::Rect {
                        position: LogicalPosition::new(rect.x, rect.y).into(),
                        size: LogicalSize::new(rect.w, rect.h).into(),
                    })
                    .is_err()
                {
                    self.core
                        .log_event("error", "webview.layout_failed", json!({"tab_id":id}));
                }
                let _ = wv.show();
            } else {
                let _ = wv.hide();
            }
        }
    }

    // --- native views --------------------------------------------------------------------------------------

    pub(crate) fn native_view(&self, id: u64) -> Option<tauri::Webview> {
        let instance = *self.lock().view_instances.get(&id)?;
        self.app.get_webview(&label(id, instance))
    }

    fn close_view(view: &tauri::Webview) {
        let _ = view.hide();
        if let Err(error) = view.close() {
            // Its unique label is never reused, and callbacks no longer own a tab.
            eprintln!("muninn: could not close {}: {error}", view.label());
        }
    }

    pub fn owns_view(&self, id: u64, instance: u64) -> bool {
        let inner = self.lock();
        inner.view_instances.get(&id) == Some(&instance)
            && !inner.pending_navigation.contains_key(&id)
            && inner.tabs.iter().any(|t| t.id == id && t.live)
    }

    fn create_view(self: &Arc<Self>, id: u64) {
        self.create_view_at(id, None);
    }

    fn create_view_at(self: &Arc<Self>, id: u64, target: Option<(String, Url)>) {
        if self.core.is_offline() {
            let mut inner = self.lock();
            if let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == id) {
                tab.restoring = false;
                tab.loading = false;
            }
            Self::bump(&mut inner);
            return;
        }
        let Some(window) = self.app.get_window(MAIN) else {
            return;
        };
        // Without the capture proxy a YouTube view would play video in YouTube's own player and
        // nothing would be cached: better no view than that.
        let Some(proxy) = self.service.proxy_url().and_then(|p| p.parse::<Url>().ok()) else {
            eprintln!(
                "muninn: the capture proxy is not running; not opening a YouTube view for tab {id}"
            );
            let mut inner = self.lock();
            if let Some(t) = inner.tabs.iter_mut().find(|t| t.id == id) {
                t.loading = false;
                t.restoring = false;
                t.title = "Capture proxy unavailable".into();
            }
            Self::bump(&mut inner);
            return;
        };
        let (instance, parsed, destination, rect) = {
            let mut inner = self.lock();
            if inner.closing_views.contains(&id) {
                inner.reopen_views.insert(id);
                return;
            }
            if inner.view_instances.contains_key(&id) {
                return;
            }
            let Some(tab) = inner.tabs.iter().find(|t| t.id == id) else {
                return;
            };
            let Loc::Yt(destination) = tab.loc() else {
                return;
            };
            let parsed = match target {
                Some((logical, url)) if &logical == destination => url,
                _ => {
                    let Ok(url) = destination.parse::<Url>() else {
                        return;
                    };
                    url
                }
            };
            let destination = destination.clone();
            inner.document_serial += 1;
            let instance = inner.document_serial;
            inner.view_instances.insert(id, instance);
            if let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == id) {
                tab.loading = true;
                tab.restoring = tab.scroll_y > 0.0 || !tab.title.is_empty();
            }
            (instance, parsed, destination, inner.rect)
        };
        let init = format!("{INJECT_JS}\n;window.__MUNINN_TAB_ID__ = {id};");
        let (s_nav, s_load, s_new) = (self.clone(), self.clone(), self.clone());
        let initial_url = parsed.clone();
        let restore_url = destination
            .parse::<Url>()
            .unwrap_or_else(|_| parsed.clone());
        let publication_restore_url = restore_url.clone();
        let mut builder = WebviewBuilder::new(label(id, instance), WebviewUrl::External(parsed))
            .user_agent(SAFARI_UA)
            .initialization_script(init)
            .on_navigation(move |u| {
                if u.host_str().is_some_and(tabs::is_youtube_host) {
                    if let Some(v) = tabs::video_id_of_url(u.as_str()) {
                        // A full page load of a video (typed link, redirect): Muninn's player takes it.
                        let shell = s_nav.clone();
                        let loc = match tabs::playlist_context_of_url(u.as_str()) {
                            Some(playlist) => Loc::WatchInPlaylist {
                                video_id: v,
                                playlist,
                            },
                            None => Loc::Watch(v),
                        };
                        tauri::async_runtime::spawn(async move {
                            if shell.owns_view(id, instance) {
                                shell.open_video_loc(id, loc, false);
                            }
                        });
                        return false;
                    }
                }
                true
            })
            .on_page_load(move |_, payload| {
                // Wry's Started is the commit event. Finished has no load identity.
                if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                    s_load.page_loaded(id, instance, payload.url(), &restore_url);
                }
            })
            .on_new_window(move |u, _features| {
                if !s_new.owns_view(id, instance) {
                    return NewWindowResponse::Deny;
                }
                // A requested new YouTube window becomes a new tab in Muninn.
                if u.host_str().is_some_and(tabs::is_youtube_host) {
                    let shell = s_new.clone();
                    let target = u.to_string();
                    tauri::async_runtime::spawn(async move {
                        if shell.owns_view(id, instance) {
                            shell.new_tab(Some(&target));
                        }
                    });
                } else {
                    let _ = crate::commands::open_in_browser(u.as_str());
                }
                NewWindowResponse::Deny
            });
        builder = builder.proxy_url(proxy);
        #[cfg(target_os = "macos")]
        {
            builder = builder.data_store_identifier(YT_STORE);
        }
        #[cfg(target_os = "linux")]
        if let Ok(dir) = self.app.path().app_data_dir() {
            builder = builder.data_directory(dir.join("webdata-youtube"));
        }
        match window.add_child(
            builder,
            LogicalPosition::new(rect.x, rect.y),
            LogicalSize::new(rect.w.max(10.0), rect.h.max(10.0)),
        ) {
            Ok(wv) => {
                crate::trust::prepare_view(self, &wv);
                #[cfg(target_os = "linux")]
                crate::linux_overlay::adopt(&wv);
                let _ = wv.hide();
                let mut inner = self.lock();
                if inner.view_instances.get(&id) != Some(&instance) {
                    drop(inner);
                    Self::close_view(&wv);
                    return;
                }
                let Some(t) = inner.tabs.iter_mut().find(|t| t.id == id) else {
                    inner.view_instances.remove(&id);
                    inner.documents.remove(&id);
                    inner.pending_navigation.remove(&id);
                    inner.confirmed_urls.remove(&id);
                    inner.early_loads.remove(&id);
                    inner.load_attempts.remove(&id);
                    drop(inner);
                    Self::close_view(&wv);
                    return;
                };
                if !matches!(t.loc(), Loc::Yt(url) if url == &destination) {
                    inner.documents.remove(&id);
                    inner.pending_navigation.remove(&id);
                    inner.confirmed_urls.remove(&id);
                    inner.early_loads.remove(&id);
                    inner.load_attempts.remove(&id);
                    inner.closing_views.insert(id);
                    inner.view_instances.remove(&id);
                    drop(inner);
                    Self::close_view(&wv);
                    let retry = {
                        let mut inner = self.lock();
                        inner.closing_views.remove(&id);
                        inner.reopen_views.remove(&id);
                        inner
                            .tabs
                            .iter()
                            .any(|t| t.id == id && t.face() == Face::Yt)
                    };
                    if retry {
                        self.create_view(id);
                        self.sync_native();
                    }
                    return;
                }
                t.live = true;
                t.yt_url = destination;
                t.native_depth = 0;
                t.native_fwd = 0;
                let url = inner.early_loads.remove(&id).unwrap_or(initial_url);
                let effect =
                    Self::apply_load(&mut inner, id, &url, &publication_restore_url, false);
                drop(inner);
                self.finish_load_event(id, instance, effect);
            }
            Err(e) => {
                eprintln!("muninn: could not create the web view for tab {id}: {e}");
                let mut inner = self.lock();
                if inner.view_instances.get(&id) != Some(&instance) {
                    return;
                }
                inner.view_instances.remove(&id);
                inner.documents.remove(&id);
                inner.pending_navigation.remove(&id);
                inner.confirmed_urls.remove(&id);
                inner.early_loads.remove(&id);
                inner.load_attempts.remove(&id);
                if let Some(t) = inner.tabs.iter_mut().find(|t| t.id == id) {
                    t.loading = false;
                    t.restoring = false;
                }
                Self::bump(&mut inner);
            }
        }
    }

    pub fn reload_live_tabs(self: &Arc<Self>) {
        let ids: Vec<(u64, Face)> = self
            .lock()
            .tabs
            .iter()
            .filter(|t| t.live)
            .map(|t| (t.id, t.face()))
            .collect();
        for (id, face) in ids {
            if face == Face::Yt {
                self.reload_browse(id, false);
            } else {
                self.hibernate_inner(id, false, Some(Face::Watch));
            }
        }
    }

    /// Google sign-in in a plain window on the same data store, for when the in-tab
    /// flow is refused. Closing it reloads the YouTube tabs so they pick the login up.
    pub fn open_signin_window(self: &Arc<Self>) -> Result<(), String> {
        self.core.require_online().map_err(|e| e.to_string())?;
        self.core.invalidate_youtube_account();
        if let Some(w) = self.app.get_webview_window("signin") {
            let _ = w.set_focus();
            return Ok(());
        }
        let url: Url = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2F".parse().map_err(|e: url::ParseError| e.to_string())?;
        #[allow(unused_mut)]
        let mut b =
            tauri::WebviewWindowBuilder::new(&self.app, "signin", WebviewUrl::External(url))
                .title("Sign in to YouTube")
                .inner_size(520.0, 720.0)
                .user_agent(SAFARI_UA);
        if let Some(p) = self.service.proxy_url().and_then(|p| p.parse::<Url>().ok()) {
            b = b.proxy_url(p);
        }
        #[cfg(target_os = "macos")]
        {
            b = b.data_store_identifier(YT_STORE);
        }
        #[cfg(target_os = "linux")]
        if let Ok(dir) = self.app.path().app_data_dir() {
            b = b.data_directory(dir.join("webdata-youtube"));
        }
        let shell = self.clone();
        let w = b.build().map_err(|e| e.to_string())?;
        w.on_window_event(move |ev| {
            if matches!(ev, tauri::WindowEvent::Destroyed) {
                shell.reload_live_tabs();
            }
        });
        Ok(())
    }

    // --- hibernation ---------------------------------------------------------------------------------------------

    pub fn hibernate(self: &Arc<Self>, id: u64) {
        self.hibernate_inner(id, false, None);
    }

    fn hibernate_inner(
        self: &Arc<Self>,
        id: u64,
        enforce_policy: bool,
        required_face: Option<Face>,
    ) -> bool {
        let instance = {
            let mut inner = self.lock();
            let min_idle_secs = if enforce_policy {
                let settings = self.core.video.settings();
                if settings.offline_mode {
                    None
                } else {
                    let live_count = inner.tabs.iter().filter(|tab| tab.live).count();
                    if !settings.auto_hibernate_tabs
                        || inner.active == Some(id)
                        || live_count <= (settings.warm_tabs as usize).max(1)
                    {
                        return false;
                    }
                    Some(settings.hibernate_after_secs as u64)
                }
            } else {
                None
            };
            let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == id && t.live) else {
                return false;
            };
            if required_face.is_some_and(|face| tab.face() != face) {
                return false;
            }
            let idle_secs = ((now_ms() - tab.last_active_ms).max(0) / 1000) as u64;
            if min_idle_secs.is_some_and(|minimum| idle_secs < minimum) {
                return false;
            }
            tab.live = false;
            tab.loading = false;
            tab.restoring = false;
            let tab = tab.clone();
            inner.closing_views.insert(id);
            let instance = inner.view_instances.remove(&id);
            inner.early_loads.remove(&id);
            inner.load_attempts.remove(&id);
            inner.documents.remove(&id);
            inner.pending_navigation.remove(&id);
            inner.confirmed_urls.remove(&id);
            self.persist(&tab, "hidden");
            Self::bump(&mut inner);
            instance
        };
        if let Some(wv) = instance.and_then(|instance| self.app.get_webview(&label(id, instance))) {
            Self::close_view(&wv);
        }
        let reopen = {
            let mut inner = self.lock();
            inner.closing_views.remove(&id);
            inner.reopen_views.remove(&id) && inner.tabs.iter().any(|t| t.id == id)
        };
        if reopen {
            self.create_view(id);
        }
        self.sync_native();
        true
    }

    /// One pass of the hibernation policy; returns the tabs put to sleep.
    pub fn hibernate_pass(self: &Arc<Self>) -> Vec<u64> {
        let settings = self.core.video.settings();
        let now = now_ms();
        let live: Vec<(u64, u64, bool)> = {
            let inner = self.lock();
            inner
                .tabs
                .iter()
                .filter(|t| t.live)
                .map(|t| {
                    (
                        t.id,
                        ((now - t.last_active_ms).max(0) / 1000) as u64,
                        inner.active == Some(t.id),
                    )
                })
                .collect()
        };
        let victims = if settings.offline_mode {
            live.iter().map(|t| t.0).collect()
        } else if !settings.auto_hibernate_tabs {
            Vec::new()
        } else {
            tabs::pick_hibernation(
                &live,
                settings.warm_tabs as usize,
                settings.hibernate_after_secs as u64,
            )
        };
        victims
            .into_iter()
            .filter(|id| self.hibernate_inner(*id, true, None))
            .collect()
    }

    pub fn start_hibernation_thread(self: &Arc<Self>) {
        let shell = self.clone();
        std::thread::Builder::new()
            .name("muninn-hibernate".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_secs(3));
                shell.adopt_imported_tabs();
                shell.hibernate_pass();
            })
            .ok();
    }

    /// CLI imports arrive as `import-*` rows: each becomes a sleeping tab unless its
    /// destination is already open, in which case the existing tab is kept untouched.
    fn adopt_imported_tabs(&self) {
        let rows = self.core.browsing.tabs().unwrap_or_default();
        self.adopt_import_rows(pending_imports(rows));
    }

    fn adopt_import_rows(&self, rows: impl IntoIterator<Item = TabRow>) {
        for row in rows {
            let loc = import_destination(&row.url);
            let (id, created) = self.find_or_open(loc);
            if created {
                let tab = {
                    let mut inner = self.lock();
                    let Some(tab) = inner.tabs.iter_mut().find(|t| t.id == id) else {
                        continue;
                    };
                    tab.title = tabs::tab_from_row(id, &row).title;
                    tab.last_active_ms = row.updated_at;
                    tab.clone()
                };
                self.persist(&tab, "hidden");
            }
            let _ = self.core.browsing.upsert_tab(
                &TabIngest {
                    tab_id: row.tab_id,
                    url: row.url,
                    state: "closed".into(),
                    ..Default::default()
                },
                now_ms(),
            );
        }
    }
}

fn youtube_tab_label(url: &str) -> String {
    let Ok(url) = Url::parse(url) else {
        return "YouTube".into();
    };
    if url.path() == "/results" {
        if let Some((_, query)) = url.query_pairs().find(|(key, _)| key == "search_query") {
            if !query.trim().is_empty() {
                return format!(
                    "Search: {}",
                    query.trim().chars().take(100).collect::<String>()
                );
            }
        }
    }
    let path = url.path().trim_end_matches('/');
    if path.is_empty() {
        "YouTube".into()
    } else {
        format!("YouTube {}", path.chars().take(100).collect::<String>())
    }
}

fn label(id: u64, instance: u64) -> String {
    format!("tab-{id}-{instance}")
}

pub fn tab_owner_of(label: &str) -> Option<(u64, u64)> {
    let (tab, instance) = label.strip_prefix("tab-")?.split_once('-')?;
    Some((tab.parse().ok()?, instance.parse().ok()?))
}

pub fn build_chrome(shell: &Arc<Shell>) -> Result<(), Box<dyn std::error::Error>> {
    let window = shell.app.get_window(MAIN).ok_or("main window missing")?;
    let ui: Url = format!("{}/ui/", shell.service.base_url()).parse()?;
    let size = window
        .inner_size()?
        .to_logical::<f64>(window.scale_factor()?);
    #[allow(unused_mut)]
    let mut builder = WebviewBuilder::new(CHROME, WebviewUrl::External(ui))
        .auto_resize()
        .disable_drag_drop_handler();
    #[cfg(target_os = "linux")]
    if let Ok(dir) = shell.app.path().app_data_dir() {
        builder = builder.data_directory(dir.join("webdata-chrome"));
    }
    let chrome = window.add_child(
        builder,
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(size.width, size.height),
    )?;
    #[cfg(target_os = "linux")]
    crate::linux_overlay::wrap_chrome(&chrome);
    #[cfg(not(target_os = "linux"))]
    let _ = chrome;
    Ok(())
}

#[cfg(test)]
mod navigation_tests {
    use super::*;

    #[test]
    fn replacement_revokes_admission_even_for_the_same_url() {
        let mut inner = Inner::default();
        inner.document_serial = 2;
        inner.documents.insert(7, (2, 1));
        inner.confirmed_urls.insert(7, HOME_URL.into());
        let first = Shell::reserve_navigation(&mut inner, 7, Some(1)).unwrap();
        let latest = Shell::reserve_navigation(&mut inner, 7, Some(1)).unwrap();
        assert_ne!(first, latest);
        assert_eq!(inner.pending_navigation.get(&7), Some(&latest.1));
        assert!(!inner.documents.contains_key(&7));
        assert!(!inner.confirmed_urls.contains_key(&7));
        assert_ne!(label(7, 1), label(7, 4));
        assert_eq!(tab_owner_of(&label(7, 4)), Some((7, 4)));
    }

    #[test]
    fn startup_protects_pending_watch_imports_but_not_closed_or_browse_imports() {
        let row = |id: &str, url: &str, state: &str| TabRow {
            tab_id: id.into(),
            url: url.into(),
            title: None,
            video_id: None,
            scroll_y: None,
            position_seconds: None,
            duration_seconds: None,
            watch_height: None,
            state: state.into(),
            updated_at: 0,
        };
        let rows = vec![
            row("import-1", "https://youtu.be/abcdefghijk", "hidden"),
            row("import-2", "https://youtu.be/lmnopqrstuv", "closed"),
            row("import-3", HOME_URL, "hidden"),
        ];
        let (restored, next_id) = tabs::restore_from_rows(&rows, None);
        assert!(restored.tabs.is_empty());
        let startup = StartupTabs {
            restored,
            next_id,
            imports: pending_imports(rows).collect(),
        };
        assert_eq!(startup.watch_ids(), vec!["abcdefghijk".to_string()]);
    }

    #[test]
    fn watch_membership_follows_the_current_destination_not_history() {
        let mut tab = Tab::new(7, Loc::Yt(HOME_URL.into()), 0);
        tab.open_video("abcdefghijk");
        let mut tabs = [tab];
        assert_eq!(watch_video_ids(&tabs), vec!["abcdefghijk".to_string()]);
        assert!(tabs[0].back().is_some());
        assert!(watch_video_ids(&tabs).is_empty());
        assert!(tabs[0].forward().is_some());
        assert_eq!(watch_video_ids(&tabs), vec!["abcdefghijk".to_string()]);
    }

    #[test]
    fn watch_return_keeps_only_a_confirmed_warm_browse_document() {
        let mut tab = Tab::new(7, Loc::Yt(HOME_URL.into()), 0);
        tab.live = true;
        tab.scroll_y = 600.0;
        assert_eq!(
            Shell::absolute_move(&mut tab, Move::ShowYt, Some(1), Some(HOME_URL)),
            None
        );
        assert_eq!(
            Shell::absolute_move(&mut tab, Move::ShowYt, Some(1), None),
            Some(1)
        );
        assert_eq!(tab.scroll_y, 600.0);
    }

    #[test]
    fn hidden_browse_scroll_is_not_restored_into_a_different_history_destination() {
        let mut tab = Tab::new(7, Loc::Watch("abcdefghijk".into()), 0);
        tab.go_yt(HOME_URL);
        tab.live = true;
        assert_eq!(
            Shell::history_move(&mut tab, true, Some(1), None),
            Some(None)
        );
        let other = "https://www.youtube.com/feed/subscriptions";
        assert!(!tab.yt_reported(other));
        tab.scroll_y = 600.0;
        assert_eq!(
            Shell::history_move(&mut tab, false, Some(1), Some(other)),
            Some(Some(1))
        );
        assert_eq!(tab.scroll_y, 0.0);
    }

    #[test]
    fn document_probe_epochs_invalidate_only_the_old_watchdog() {
        let mut inner = Inner::default();
        let url: Url = HOME_URL.parse().unwrap();
        let mut tab = Tab::new(7, Loc::Yt(HOME_URL.into()), 0);
        tab.live = true;
        tab.restoring = true;
        tab.scroll_y = 600.0;
        inner.tabs.push(tab);
        inner.view_instances.insert(7, 42);
        let Some(LoadEffect::Watchdog(old, _)) =
            Shell::apply_load(&mut inner, 7, &url, &url, false)
        else {
            panic!("expected a load watchdog");
        };
        assert!(Shell::current_attempt(&inner, 7, 42, old));
        assert!(matches!(
            Shell::apply_load(&mut inner, 7, &url, &url, true),
            Some(LoadEffect::Report(_, _, Some(y))) if y == 600.0
        ));
        assert!(!Shell::retire_expired_load(&mut inner, 7, 42, old));
        let Some(LoadEffect::Watchdog(new, _)) =
            Shell::apply_load(&mut inner, 7, &url, &url, false)
        else {
            panic!("expected a new load watchdog");
        };
        assert!(!Shell::current_attempt(&inner, 7, 42, old));
        assert!(Shell::current_attempt(&inner, 7, 42, new));
        assert!(!Shell::retire_expired_load(&mut inner, 7, 42, old));
        assert!(Shell::retire_expired_load(&mut inner, 7, 42, new));
        assert_eq!(inner.tabs[0].scroll_y, 600.0);
        assert!(!inner.view_instances.contains_key(&7));
    }
}
