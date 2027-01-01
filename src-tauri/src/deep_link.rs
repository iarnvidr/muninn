//! Public app links open the same tabs as the address bar, with no CLI bridge.
use url::Url;

/// Accept a direct HTTP(S) media URL or one explicit app-link open action.
/// In particular, never turn a malformed app link into an external-browser launch.
pub fn media_target(link: &str) -> Option<Url> {
    if link.len() > 16_384 {
        return None;
    }
    let link = Url::parse(link).ok()?;
    let target = if link.scheme() == "muninn" {
        if link.host_str() != Some("open")
            || !matches!(link.path(), "" | "/")
            || !link.username().is_empty()
            || link.password().is_some()
            || link.port().is_some()
            || link.fragment().is_some()
        {
            return None;
        }
        let mut parameters = link.query_pairs();
        let (key, value) = parameters.next()?;
        if key != "url" || parameters.next().is_some() {
            return None;
        }
        Url::parse(&value).ok()?
    } else {
        link
    };
    let host = target.host_str()?;
    if !matches!(target.scheme(), "http" | "https")
        || !target.username().is_empty()
        || target.password().is_some()
        || target.port().is_some()
    {
        return None;
    }
    if is_player_link(&target) {
        return Some(target);
    }
    if !(host == "youtu.be" || muninn_client::tabs::is_youtube_host(host)) {
        return None;
    }
    // The normal tab router sends non-video short links back to the browser.
    // Reject those here rather than create a handoff loop with an external caller.
    if host == "youtu.be" && muninn_client::tabs::video_id_of_url(target.as_str()).is_none() {
        return None;
    }
    Some(target)
}

/// Non-YouTube links go only to the chrome's single-item router. It validates
/// the complete URL before requesting media, never opening an external site.
pub fn is_player_link(url: &Url) -> bool {
    if url.scheme() != "https" || url.as_str().len() > 2048 {
        return false;
    }
    match url.host_str().unwrap_or_default() {
        "instagram.com" | "www.instagram.com" | "m.instagram.com" => {
            url.path_segments().is_some_and(|mut segments| {
                segments.any(|s| matches!(s, "p" | "reel" | "reels" | "tv"))
            })
        }
        "vm.tiktok.com" | "vt.tiktok.com" => url.path().len() > 1,
        "tiktok.com" | "www.tiktok.com" | "m.tiktok.com" => {
            url.path().starts_with("/@") || url.path().starts_with("/t/")
        }
        _ => {
            matches!(url.path(), "/ui" | "/ui/")
                && [
                    option_env!("MUNINN_PUBLIC_ORIGIN"),
                    option_env!("MUNINN_SOCIAL_ORIGIN"),
                ]
                .into_iter()
                .flatten()
                .any(|origin| origin == url.origin().ascii_serialization())
                && url
                    .query_pairs()
                    .any(|(key, _)| matches!(key.as_ref(), "post" | "video"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_post_links_use_the_single_player() {
        for value in [
            "https://www.instagram.com/reel/Abc_123/",
            "https://vm.tiktok.com/Example/",
            "https://www.tiktok.com/@author/video/123456789012345",
        ] {
            assert!(is_player_link(&media_target(&app_link(value)).unwrap()));
        }
        for value in [
            "https://instagram.com.evil.example/reel/Abc_123/",
            "http://www.tiktok.com/@author/video/123456789012345",
            "https://example.com/ui/?post=a",
            "https://www.instagram.com/accounts/login/",
        ] {
            assert!(media_target(&app_link(value)).is_none());
        }
    }

    fn app_link(target: &str) -> String {
        let mut link = Url::parse("muninn://open").unwrap();
        link.query_pairs_mut().append_pair("url", target);
        link.into()
    }

    #[test]
    fn accepts_youtube_pages_and_preserves_the_target_query() {
        for target in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=35&list=PLtest",
            "https://youtu.be/dQw4w9WgXcQ?t=35",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ",
            "https://music.youtube.com/",
            "https://www.youtube.com/@channel",
            "https://www.youtube.com/results?search_query=a%26b+exercise",
        ] {
            assert_eq!(
                media_target(&app_link(target)),
                Some(Url::parse(target).unwrap())
            );
            assert_eq!(media_target(target), Some(Url::parse(target).unwrap()));
        }
    }

    #[test]
    fn rejects_external_targets_credentials_and_non_web_schemes() {
        for target in [
            "https://example.com/",
            "https://youtube.com.evil.example/",
            "https://youtube.com@evil.example/",
            "https://user:secret@youtube.com/",
            "https://youtube.com:8443/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "muninn://open",
            "https://youtu.be/",
            "https://youtu.be/short",
        ] {
            assert!(media_target(&app_link(target)).is_none(), "{target}");
            assert!(media_target(target).is_none(), "{target}");
        }
    }

    #[test]
    fn rejects_ambiguous_or_unsupported_actions() {
        for link in [
            "https://open?url=https%3A%2F%2Fyoutube.com",
            "muninn://cache?url=https%3A%2F%2Fyoutube.com",
            "muninn://open/extra?url=https%3A%2F%2Fyoutube.com",
            "muninn://user@open?url=https%3A%2F%2Fyoutube.com",
            "muninn://open:123?url=https%3A%2F%2Fyoutube.com",
            "muninn://open?url=https%3A%2F%2Fyoutube.com#extra",
            "muninn://open?url=https%3A%2F%2Fyoutube.com&url=https%3A%2F%2Fyoutu.be",
            "muninn://open?url=https%3A%2F%2Fyoutube.com&download=true",
            "muninn://open?url=%ZZ",
            "muninn://open",
        ] {
            assert!(media_target(link).is_none(), "{link}");
        }
        assert!(media_target(&"x".repeat(16_385)).is_none());
    }

    #[test]
    fn accepted_targets_never_route_back_to_an_external_browser() {
        for target in [
            "https://youtu.be/dQw4w9WgXcQ?t=35",
            "https://www.youtube.com:443/watch?v=dQw4w9WgXcQ",
            "http://youtube.com/playlist?list=PLexample",
            "https://www.youtube.com/results?search_query=rust",
        ] {
            let target = media_target(&app_link(target)).unwrap();
            assert!(!matches!(
                muninn_client::tabs::classify_input(target.as_str()),
                muninn_client::tabs::Input::External(_)
            ));
        }
    }
}
