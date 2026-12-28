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

/// Keep a native helper's temporary file alive only for its own retry.
pub(crate) struct MediaRetry {
    pub session: crate::ytdlp::MediaSession,
    _jar: Option<CookieFile>,
}

// The broader diagnostic categories also include regional blocks and bot
// checks. Neither is permission to switch a public request to the account.
fn account_required(message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&[
        "not a bot",
        "captcha",
        "automated",
        "too many requests",
        "http error 429",
        "your country",
        "your region",
        "geo-restrict",
        "geo restrict",
        "has been removed",
        "deleted video",
        "video is no longer available",
        "not available in this country",
    ]) {
        return false;
    }
    has(&[
        "confirm your age",
        "verify your age",
        "age restricted",
        "age-restricted",
        "inappropriate for some users",
        "members only",
        "members-only",
        "join this channel",
        "private video",
        "login required",
        "sign in to watch",
        "sign in to view",
        "sign in to access",
        "log in to watch",
        "requires authentication",
        "must be logged in",
        "requires a paid membership",
    ])
}

impl Core {
    pub(crate) fn youtube_retry(&self, id: &str, message: &str) -> Option<MediaRetry> {
        use crate::ytdlp::MediaSession;
        if id.starts_with("tt_")
            || !crate::util::valid_video_id(id)
            || !account_required(message)
            || self.is_offline()
        {
            return None;
        }
        let reader = self.youtube_cookie_reader.read().ok()?.clone();
        if let Some(reader) = reader {
            let now = self.now() / 1000;
            let mut rows = reader().ok()?;
            rows.retain(|c| !matches!(c.expires, Some(t) if t > 0 && t <= now));
            if !youtube_login_present(&rows) {
                return None;
            }
            let text: String = rows.iter().filter_map(cookie_line).collect();
            let jar = write_cookie_file(&text).ok()??;
            return Some(MediaRetry {
                session: MediaSession::Jar(jar.path().to_owned()),
                _jar: Some(jar),
            });
        }
        // Only the PWA launcher sets this to its own dedicated YouTube profile.
        // Never consult the user's default Chrome profile or either social account.
        let profile = PathBuf::from(std::env::var_os("MUNINN_YOUTUBE_PROFILE")?);
        if !profile.is_absolute() || profile.file_name()? != "tailnet-browser" || !profile.is_dir()
        {
            return None;
        }
        Some(MediaRetry {
            session: MediaSession::MuninnChromium(profile),
            _jar: None,
        })
    }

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
pub(crate) fn fixture_login() -> CookieReader {
    std::sync::Arc::new(|| {
        Ok(vec![YoutubeCookie {
            domain: ".youtube.com".into(),
            name: "SID".into(),
            path: "/".into(),
            value: "fixture-only".into(),
            expires: None,
            secure: true,
            http_only: true,
        }])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn account_retry_only_for_account_gates() {
        for reason in [
            "Sign in to confirm your age",
            "Age-restricted",
            "members-only",
            "Private video. Sign in if you have access",
            "Login required",
        ] {
            assert!(account_required(reason), "{reason}");
        }
        for reason in [
            "Sign in to confirm you're not a bot",
            "HTTP Error 403",
            "not available in your country",
            "timed out",
            "format unavailable",
            "captcha",
            "HTTP Error 429",
            "Video unavailable",
            "Private video has been removed",
            "Please sign in to confirm you’re not a bot. Use --cookies",
        ] {
            assert!(!account_required(reason), "{reason}");
        }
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
}
