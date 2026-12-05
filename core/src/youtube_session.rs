//! Native browser credentials, never serialized into IPC, settings or diagnostics.
use crate::{Core, Result};
use serde::Deserialize;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub type CookieReader = std::sync::Arc<dyn Fn() -> Result<Vec<YoutubeCookie>> + Send + Sync>;

// Deliberately neither Debug nor Serialize: values are credentials.
pub struct YoutubeCookie {
    pub domain: String,
    pub path: String,
    pub name: String,
    pub value: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<i64>,
}

#[allow(dead_code)] // wired in a follow-up PR
pub(crate) fn cookie_header_for(
    cookies: &[YoutubeCookie],
    url: &str,
    now_seconds: i64,
) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority)
        .split(':')
        .next()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let secure = scheme.eq_ignore_ascii_case("https");
    let path = rest
        .find('/')
        .map(|i| rest[i..].split(['?', '#']).next().unwrap_or("/"))
        .unwrap_or("/");
    let values: Vec<String> = cookies
        .iter()
        .filter(|c| {
            let domain = c.domain.trim_start_matches('.').to_ascii_lowercase();
            let domain_match = host == domain || host.ends_with(&format!(".{domain}"));
            let path_match = path == c.path
                || path
                    .strip_prefix(&c.path)
                    .is_some_and(|s| c.path.ends_with('/') || s.starts_with('/'));
            domain_match
                && path_match
                && (!c.secure || secure)
                && c.expires.map_or(true, |e| e <= 0 || e > now_seconds)
                && !c.name.is_empty()
                && !c.name.chars().any(char::is_control)
                && !c.value.chars().any(char::is_control)
        })
        .map(|c| format!("{}={}", c.name, c.value))
        .collect();
    (!values.is_empty()).then(|| values.join("; "))
}

pub fn youtube_domain(domain: &str) -> bool {
    let domain = domain.trim_start_matches('.');
    domain == "youtube.com" || domain.ends_with(".youtube.com")
}

/// Presence only: this never proves server acceptance or an account identity.
pub fn youtube_login_present(cookies: &[YoutubeCookie]) -> bool {
    cookies.iter().any(|c| {
        !c.value.is_empty()
            && cookie_line(c).is_some()
            && matches!(
                c.name.as_str(),
                "SID" | "SAPISID" | "__Secure-1PSID" | "__Secure-3PSID"
            )
    })
}

fn cookie_line_for(cookie: &YoutubeCookie, domain: &str) -> Option<String> {
    let host = cookie.domain.trim_start_matches('.');
    if !(host == domain || host.ends_with(&format!(".{domain}")))
        || cookie.name.is_empty()
        || !cookie.path.starts_with('/')
        || [&cookie.domain, &cookie.path, &cookie.name, &cookie.value]
            .iter()
            .any(|s| s.chars().any(char::is_control))
    {
        return None;
    }
    Some(format!(
        "{}{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        if cookie.http_only { "#HttpOnly_" } else { "" },
        cookie.domain,
        if cookie.domain.starts_with('.') {
            "TRUE"
        } else {
            "FALSE"
        },
        cookie.path,
        if cookie.secure { "TRUE" } else { "FALSE" },
        cookie.expires.unwrap_or(0),
        cookie.name,
        cookie.value
    ))
}

fn cookie_line(cookie: &YoutubeCookie) -> Option<String> {
    cookie_line_for(cookie, "youtube.com")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserCookie {
    domain: String,
    path: String,
    name: String,
    value: String,
    secure: bool,
    http_only: bool,
    expires: Option<i64>,
}

/// A separate private jar for each helper. yt-dlp can rewrite its jar on exit;
/// sharing one between concurrent jobs would race. Drop removes it on all exits.
pub(crate) struct CookieFile {
    directory: PathBuf,
    path: PathBuf,
}
impl CookieFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn args(&self) -> [String; 2] {
        ["--cookies".into(), self.path.display().to_string()]
    }
}
impl Drop for CookieFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

pub(crate) struct YoutubeCookieSnapshot {
    cookies: Vec<YoutubeCookie>,
    source: &'static str,
    login_present: bool,
}

impl std::fmt::Debug for YoutubeCookieSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YoutubeCookieSnapshot")
            .field("cookie_count", &self.cookies.len())
            .finish()
    }
}

impl Core {
    /// The TikTok session lives in a different private browser jar. Never hand
    /// TikTok cookies to a YouTube download (or vice versa). This path is set by
    /// the server launcher and is deliberately absent from public APIs.
    pub(crate) fn tiktok_cookie_file(&self) -> Result<Option<CookieFile>> {
        let Some(path) = std::env::var_os("MUNINN_BROWSER_TIKTOK_COOKIE_FILE").map(PathBuf::from)
        else {
            return Ok(None);
        };
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(crate::Error::other("TikTok browser session unavailable")),
        };
        if !meta.file_type().is_file() || meta.len() > 65536 {
            return Err(crate::Error::other("TikTok browser session invalid"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(crate::Error::other("TikTok browser session is not private"));
            }
        }
        let data = std::fs::read(&path)
            .map_err(|_| crate::Error::other("TikTok browser session unavailable"))?;
        let rows: Vec<BrowserCookie> = serde_json::from_slice(&data)
            .map_err(|_| crate::Error::other("TikTok browser session invalid"))?;
        if rows.len() > 512 {
            return Err(crate::Error::other("Too many TikTok browser cookies"));
        }
        let text: String = rows
            .into_iter()
            .filter_map(|c| {
                cookie_line_for(
                    &YoutubeCookie {
                        domain: c.domain,
                        path: c.path,
                        name: c.name,
                        value: c.value,
                        secure: c.secure,
                        http_only: c.http_only,
                        expires: c.expires,
                    },
                    "tiktok.com",
                )
            })
            .collect();
        write_cookie_file(&text)
    }

    /// Only native code calls this; a delayed cookie read cannot restore a
    /// signed-out or replaced account's credentials.
    pub fn observe_youtube_cookies(
        &self,
        key: &str,
        changed_at: i64,
        cookies: Vec<YoutubeCookie>,
    ) -> bool {
        let mut account = self.account.write().unwrap_or_else(|e| e.into_inner());
        if account.signed_in != Some(true)
            || account.key.as_deref() != Some(key)
            || account.changed_at != changed_at
        {
            return false;
        }
        account.cookies = cookies
            .into_iter()
            .filter(|c| cookie_line(c).is_some())
            .collect();
        true
    }

    fn youtube_cookie_snapshot(&self) -> Result<YoutubeCookieSnapshot> {
        // Browser credentials are authoritative. Page account IDs are only for
        // account-bound subscription actions, and may not exist at startup.
        let reader = self
            .youtube_cookie_reader
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let now_seconds = self.now().div_euclid(1000);
        let current = |c: &YoutubeCookie| {
            c.expires
                .map_or(true, |expiry| expiry <= 0 || expiry > now_seconds)
        };
        let (cookies, source, login_present) = if let Some(reader) = reader {
            let cookies = reader().map_err(|_| {
                self.log_event(
                    "warn",
                    "youtube.session",
                    serde_json::json!({"source":"native_browser","state":"unavailable"}),
                );
                crate::Error::other(
                    "Could not read the YouTube browser session. Retry the download.",
                )
            })?;
            let cookies: Vec<_> = cookies
                .into_iter()
                .filter(|c| current(c) && cookie_line(c).is_some())
                .collect();
            let login = youtube_login_present(&cookies);
            (cookies, "native_browser", login)
        } else {
            let account = self.account.read().unwrap_or_else(|e| e.into_inner());
            let cookies = if account.signed_in == Some(true) {
                account
                    .cookies
                    .iter()
                    .filter(|c| current(c) && cookie_line(c).is_some())
                    .map(|c| YoutubeCookie {
                        domain: c.domain.clone(),
                        path: c.path.clone(),
                        name: c.name.clone(),
                        value: c.value.clone(),
                        secure: c.secure,
                        http_only: c.http_only,
                        expires: c.expires,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            (cookies, "observation", false)
        };
        Ok(YoutubeCookieSnapshot {
            cookies,
            source,
            login_present,
        })
    }

    pub(crate) fn youtube_cookie_snapshot_and_file(
        &self,
    ) -> Result<(
        Option<CookieFile>,
        Option<std::sync::Arc<Vec<YoutubeCookie>>>,
    )> {
        let snapshot = self.youtube_cookie_snapshot()?;
        let text = snapshot
            .cookies
            .iter()
            .filter_map(cookie_line)
            .collect::<String>();
        let diagnostics = snapshot
            .cookies
            .iter()
            .map(|c| serde_json::json!({"name":c.name,"expires":c.expires}))
            .collect::<Vec<_>>();
        self.log_event("info", "youtube.session", serde_json::json!({"source":snapshot.source,"jar_supplied":!text.is_empty(),"login_present":snapshot.login_present,"helper_version":self.tools().ytdlp.version,"jar_entries":diagnostics}));
        let cookies = (!snapshot.cookies.is_empty()).then(|| std::sync::Arc::new(snapshot.cookies));
        Ok((write_cookie_file(&text)?, cookies))
    }

    pub(crate) fn youtube_cookie_file(&self) -> Result<Option<CookieFile>> {
        self.youtube_cookie_snapshot_and_file()
            .map(|(file, _)| file)
    }
}

fn write_cookie_file(text: &str) -> Result<Option<CookieFile>> {
    if text.is_empty() {
        return Ok(None);
    }
    let directory = std::env::temp_dir().join(format!("muninn-session-{}", uuid::Uuid::new_v4()));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&directory)?;
    let jar = CookieFile {
        path: directory.join("cookies.txt"),
        directory,
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(jar.path())?;
    file.write_all(b"# Netscape HTTP Cookie File\n")?;
    file.write_all(text.as_bytes())?;
    Ok(Some(jar))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::testutil::test_core;
    fn cookie(domain: &str) -> YoutubeCookie {
        YoutubeCookie {
            domain: domain.into(),
            path: "/".into(),
            name: "SID".into(),
            value: "synthetic-secret".into(),
            secure: true,
            http_only: true,
            expires: None,
        }
    }
    #[test]
    fn cookie_header_obeys_domain_path_secure_and_expiry_rules() {
        let mut c = cookie(".example.com");
        c.secure = false;
        assert_eq!(
            cookie_header_for(&[c], "http://example.com/", 10).as_deref(),
            Some("SID=synthetic-secret")
        );
        let mut c = cookie("example.com");
        c.secure = false;
        assert_eq!(
            cookie_header_for(&[c], "https://sub.example.com/", 10).as_deref(),
            Some("SID=synthetic-secret")
        );
        let mut c = cookie("example.com");
        c.secure = false;
        assert_eq!(cookie_header_for(&[c], "https://notexample.com/", 10), None);
        let mut c = cookie("example.com");
        c.secure = false;
        c.path = "/watch".into();
        assert_eq!(
            cookie_header_for(&[c], "https://example.com/other", 10),
            None
        );
        let c = cookie("example.com");
        assert_eq!(cookie_header_for(&[c], "http://example.com/", 10), None);
        let mut c = cookie("example.com");
        c.secure = false;
        c.expires = Some(10);
        assert_eq!(cookie_header_for(&[c], "http://example.com/", 10), None);
        let mut c = cookie("example.com");
        c.secure = false;
        c.expires = Some(0);
        assert_eq!(
            cookie_header_for(&[c], "http://example.com/", 10).as_deref(),
            Some("SID=synthetic-secret")
        );
    }

    #[test]
    fn login_presence_requires_a_valid_youtube_login_cookie() {
        assert!(youtube_login_present(&[cookie(".youtube.com")]));
        assert!(!youtube_login_present(&[cookie(".example.com")]));
        let mut invalid = cookie(".youtube.com");
        invalid.value = "bad\nvalue".into();
        assert!(!youtube_login_present(&[invalid]));
        let mut anonymous = cookie(".youtube.com");
        anonymous.name = "PREF".into();
        assert!(!youtube_login_present(&[anonymous]));
        let mut empty = cookie(".youtube.com");
        empty.value.clear();
        assert!(!youtube_login_present(&[empty]));
        assert!(!youtube_login_present(&[]));
    }
    #[test]
    fn snapshot_and_file_reads_once_and_debug_hides_cookie_values() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let (_d, core) = test_core(None, None);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        *core.youtube_cookie_reader.write().unwrap() = Some(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(vec![cookie(".youtube.com")])
        }));
        let (file, snapshot) = core.youtube_cookie_snapshot_and_file().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(file.is_some());
        let debug = format!(
            "{:?}",
            YoutubeCookieSnapshot {
                cookies: vec![cookie(".youtube.com")],
                source: "native_browser",
                login_present: true,
            }
        );
        assert!(!debug.contains("synthetic-secret"));
        drop(file);
    }

    #[test]
    fn diagnostics_only_describe_cookie_names_and_expiry() {
        let (_d, core) = test_core(None, None);
        let future = core.now().div_euclid(1000) + 86_400;
        *core.youtube_cookie_reader.write().unwrap() = Some(std::sync::Arc::new(move || {
            let mut c = cookie(".youtube.com");
            c.expires = Some(future);
            let mut expired = cookie(".youtube.com");
            expired.name = "EXPIRED".into();
            expired.expires = Some(1);
            Ok(vec![c, expired])
        }));
        let _jar = core.youtube_cookie_file().unwrap();
        let events = core.logs(100);
        let session = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["event"] == "youtube.session")
            .unwrap();
        let entries = session["data"]["jar_entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["name"], "SID");
        assert_eq!(entries[0]["expires"], future);
        assert!(!events.to_string().contains("EXPIRED"));
        assert!(!events.to_string().contains("synthetic-secret"));
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                assert!(!events.to_string().contains(&home));
            }
        }
    }

    #[test]
    fn live_reader_works_before_page_observation_and_refreshes_each_helper() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let (_d, core) = test_core(None, None);
        assert_eq!(core.youtube_account()["state"], "unknown");
        let generation = Arc::new(AtomicUsize::new(0));
        let state = generation.clone();
        *core.youtube_cookie_reader.write().unwrap() = Some(Arc::new(move || {
            let n = state.load(Ordering::SeqCst);
            if n == 2 {
                return Ok(vec![]);
            }
            let mut c = cookie(".youtube.com");
            c.value = format!("fixture-generation-{n}");
            Ok(vec![c])
        }));
        let first = core.youtube_cookie_file().unwrap().unwrap();
        assert!(std::fs::read_to_string(first.path())
            .unwrap()
            .contains("fixture-generation-0"));
        generation.store(1, Ordering::SeqCst);
        let second = core.youtube_cookie_file().unwrap().unwrap();
        assert!(std::fs::read_to_string(second.path())
            .unwrap()
            .contains("fixture-generation-1"));
        generation.store(2, Ordering::SeqCst);
        assert!(core.youtube_cookie_file().unwrap().is_none());
        assert!(!core.logs(100).to_string().contains("fixture-generation"));
        assert!(!core.logs(100).to_string().contains("synthetic-secret"));
        let events = core.logs(100);
        let session = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["event"] == "youtube.session")
            .unwrap();
        assert_eq!(session["data"]["source"], "native_browser");
        assert_eq!(session["data"]["jar_supplied"], true);
        assert_eq!(session["data"]["login_present"], true);
        assert!(!events.to_string().contains("fixture-generation-0"));
        *core.youtube_cookie_reader.write().unwrap() = Some(Arc::new(|| {
            Err(crate::Error::other("fixture-private-error"))
        }));
        assert!(
            core.youtube_cookie_file().is_err(),
            "a failed native read must not silently start anonymously"
        );
        assert!(!core.logs(100).to_string().contains("fixture-private-error"));
    }
    #[test]
    fn zero_expiry_is_session_cookie_but_positive_expired_rows_are_excluded() {
        use std::sync::Arc;
        let (_d, core) = test_core(None, None);
        core.set_now_for_tests(Some(1_000_000));
        let mut zero = cookie("youtube.com");
        zero.name = "ZERO".into();
        zero.expires = Some(0);
        let mut negative = cookie("youtube.com");
        negative.name = "NEGATIVE".into();
        negative.expires = Some(-1);
        let mut one = cookie("youtube.com");
        one.name = "ONE".into();
        one.expires = Some(1);
        let mut now = cookie("youtube.com");
        now.name = "NOW".into();
        now.expires = Some(1_000);
        let rows = Arc::new(vec![zero, negative, one, now]);
        let copy = rows.clone();
        *core.youtube_cookie_reader.write().unwrap() = Some(Arc::new(move || {
            Ok(copy
                .iter()
                .map(|c| YoutubeCookie {
                    domain: c.domain.clone(),
                    path: c.path.clone(),
                    name: c.name.clone(),
                    value: c.value.clone(),
                    secure: c.secure,
                    http_only: c.http_only,
                    expires: c.expires,
                })
                .collect())
        }));
        let jar = core.youtube_cookie_file().unwrap().unwrap();
        let text = std::fs::read_to_string(jar.path()).unwrap();
        assert!(text.contains("\t0\tZERO\t") && text.contains("\t-1\tNEGATIVE\t"));
        assert!(!text.contains("\t1\tONE\t") && !text.contains("\t1000\tNOW\t"));
    }

    #[test]
    fn live_reader_excludes_expired_rows_at_one_fixed_time() {
        use std::sync::Arc;
        let (_d, core) = test_core(None, None);
        core.set_now_for_tests(Some(1_000_000));
        let mut expired = cookie(".youtube.com");
        expired.expires = Some(999);
        let mut exactly_now = cookie("youtube.com");
        exactly_now.expires = Some(1000);
        let mut future = cookie("youtube.com");
        future.name = "FUTURE".into();
        future.expires = Some(1001);
        let mut session = cookie("youtube.com");
        session.expires = None;
        let rows = vec![expired, exactly_now, session, future];
        // Install the fixture rows through the native reader.
        let rows = std::sync::Arc::new(rows);
        let copy = rows.clone();
        *core.youtube_cookie_reader.write().unwrap() = Some(Arc::new(move || {
            Ok(copy
                .iter()
                .map(|c| YoutubeCookie {
                    domain: c.domain.clone(),
                    path: c.path.clone(),
                    name: c.name.clone(),
                    value: c.value.clone(),
                    secure: c.secure,
                    http_only: c.http_only,
                    expires: c.expires,
                })
                .collect())
        }));
        let jar = core.youtube_cookie_file().unwrap().unwrap();
        let text = std::fs::read_to_string(jar.path()).unwrap();
        assert!(!text.contains("999") && !text.contains("1000"));
        assert!(text.contains("\t0\tSID\t") && text.contains("\t1001\tFUTURE\t"));
        drop(jar);
        *core.youtube_cookie_reader.write().unwrap() = Some(Arc::new(|| {
            Ok(vec![{
                let mut c = cookie(".youtube.com");
                c.expires = Some(1000);
                c
            }])
        }));
        assert!(core.youtube_cookie_file().unwrap().is_none());
    }

    #[test]
    fn native_session_is_private_scoped_and_removed_after_helper_exits() {
        let (_d, core) = test_core(None, None);
        core.set_now_for_tests(Some(1000));
        let key = "a".repeat(64);
        core.observe_youtube_account(true, Some(&key), 100).unwrap();
        let mut injected = cookie(".youtube.com");
        injected.value = "bad\n.youtube.com\tTRUE".into();
        assert!(core.observe_youtube_cookies(
            &key,
            100,
            vec![
                cookie(".youtube.com"),
                cookie("youtube.com.attacker.test"),
                cookie("accounts.google.com"),
                injected
            ]
        ));
        let jar = core.youtube_cookie_file().unwrap().unwrap();
        let path = jar.path().to_owned();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Netscape HTTP Cookie File\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tsynthetic-secret\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        let other = core.youtube_cookie_file().unwrap().unwrap();
        assert_ne!(jar.path(), other.path());
        assert!(!core
            .youtube_account()
            .to_string()
            .contains("synthetic-secret"));
        drop(jar);
        assert!(!path.exists());
        core.observe_youtube_account(false, None, 200).unwrap();
        assert!(!core.observe_youtube_cookies(&key, 100, vec![cookie(".youtube.com")]));
        assert!(core.youtube_cookie_file().unwrap().is_none());
        core.observe_youtube_account(true, Some(&key), 300).unwrap();
        core.observe_youtube_cookies(&key, 300, vec![cookie(".youtube.com")]);
        core.observe_youtube_account(true, Some(&"b".repeat(64)), 400)
            .unwrap();
        assert!(core.youtube_cookie_file().unwrap().is_none());
        assert!(!core.observe_youtube_cookies(&key, 300, vec![cookie(".youtube.com")]));
        core.invalidate_youtube_account();
        assert!(core.youtube_cookie_file().unwrap().is_none());
    }
}
