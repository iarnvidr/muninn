//! HTTP boundaries for GitHub API discovery and Tauri's manifest client.
use super::{
    check_names_passed, contains_native_artifact, pr_build_candidates, release_endpoint, transport,
    DownloadError, PrBuild, RequestGuard, REPOSITORY,
};
use reqwest::{header, redirect::Policy, Client, ClientBuilder};
use serde_json::Value;
use std::time::Duration;
use url::{Host, Url};

const MAX_API_BYTES: usize = 2 * 1024 * 1024;

pub(super) struct Github<'a> {
    client: Client,
    request: &'a RequestGuard,
}

impl<'a> Github<'a> {
    pub(super) fn new(request: &'a RequestGuard) -> Result<Self, DownloadError> {
        let client = transport::client_builder()
            .redirect(Policy::none())
            .build()
            .map_err(|_| github_error("GitHub discovery is unavailable."))?;
        Ok(Self { client, request })
    }

    async fn json(
        &self,
        path: &str,
        timeout: Duration,
        failure: &'static str,
    ) -> Result<Value, DownloadError> {
        // Callers supply fixed paths, numeric IDs or a validated hexadecimal SHA.
        let request = self
            .client
            .get(format!("https://api.github.com/repos/{REPOSITORY}/{path}"))
            .header(header::USER_AGENT, "Muninn updater")
            .header(header::ACCEPT, "application/vnd.github+json")
            .timeout(timeout);
        self.request.ensure_online()?;
        let response = request.send().await;
        self.request.ensure_online()?;
        let mut response = response.map_err(|_| github_error(failure))?;
        // With redirects disabled, a 3xx is returned as-is, not as a reqwest error.
        if !response.status().is_success() {
            return Err(github_error(failure));
        }
        let mut bytes = Vec::new();
        loop {
            let chunk = response.chunk().await;
            self.request.ensure_online()?;
            let Some(chunk) = chunk.map_err(|_| github_error(failure))? else {
                break;
            };
            if chunk.len() > MAX_API_BYTES - bytes.len() {
                return Err(github_error("GitHub response is too large."));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| github_error("Invalid GitHub response."))
    }

    pub(super) async fn release_endpoint(&self, previews: bool) -> Result<String, DownloadError> {
        let listing = self
            .json(
                "releases?per_page=100",
                Duration::from_secs(20),
                "Could not check releases. Check your connection and try again.",
            )
            .await?;
        release_endpoint(&listing, previews).map_err(github_error)
    }

    async fn pr_json(&self, path: &str) -> Result<Value, DownloadError> {
        self.json(
            path,
            Duration::from_secs(12),
            "Could not check PR builds. Check your connection and try again.",
        )
        .await
    }

    pub(super) async fn latest_pr_build(&self) -> Result<PrBuild, DownloadError> {
        let listing = self
            .pr_json(
                "actions/workflows/macos.yml/runs?event=pull_request&status=success&per_page=25",
            )
            .await?;
        // Bound API calls (and public rate-limit usage); never fetch code from PRs.
        for build in pr_build_candidates(&listing).into_iter().take(5) {
            let pr = self.pr_json(&format!("pulls/{}", build.number)).await?;
            if pr["state"] != "open"
                || pr["head"]["sha"] != build.sha
                || pr["head"]["repo"]["full_name"] != REPOSITORY
            {
                continue;
            }
            let checks = self
                .pr_json(&format!("commits/{}/check-runs?per_page=100", build.sha))
                .await?;
            if !check_names_passed(&checks, &build.sha) {
                continue;
            }
            let artifacts = self
                .pr_json(&format!(
                    "actions/runs/{}/artifacts?per_page=100",
                    build.run_id
                ))
                .await?;
            if contains_native_artifact(&artifacts, &build.sha) {
                return Ok(build);
            }
        }
        Err(github_error(
            "No PR build has both passing checks and an unexpired macOS artifact yet.",
        ))
    }
}

fn github_error(message: impl Into<String>) -> DownloadError {
    DownloadError::new(message, "release_discovery_failed")
}

pub(super) fn is_loopback(url: &Url) -> bool {
    url.scheme() == "http"
        && url.username().is_empty()
        && url.password().is_none()
        && match url.host() {
            Some(Host::Ipv4(addr)) => addr.is_loopback(),
            Some(Host::Ipv6(addr)) => addr.is_loopback(),
            _ => false,
        }
}

fn allowed_manifest_redirect(from: &Url, to: &Url, smoke_mode: bool) -> bool {
    if smoke_mode && is_loopback(from) {
        return is_loopback(to) && from.origin() == to.origin();
    }
    if to.scheme() != "https"
        || to.port().is_some()
        || !to.username().is_empty()
        || to.password().is_some()
    {
        return false;
    }
    // /releases/latest/download/latest.json redirects to the fixed tag on
    // GitHub, then to the signed release asset URL. Allow those HTTPS hops,
    // not arbitrary third-party redirects or other github.com resources.
    match to.host_str() {
        Some("github.com") => {
            from.host_str() == Some("github.com")
                && to.path().starts_with("/iarnvidr/muninn/releases/download/")
                && to.path().ends_with("/latest.json")
        }
        Some(
            "release-assets.githubusercontent.com"
            | "objects.githubusercontent.com"
            | "github-releases.githubusercontent.com",
        ) => true,
        _ => false,
    }
}

pub(super) fn manifest_client(
    client: ClientBuilder,
    request: RequestGuard,
    smoke_mode: bool,
) -> ClientBuilder {
    transport::install_crypto_provider();
    let client = if smoke_mode {
        client.no_proxy()
    } else {
        client
    };
    client
        .referer(false)
        .retry(reqwest::retry::never())
        .redirect(Policy::custom(move |hop| {
            if request.block().is_none()
                && hop.previous().len() < 10
                && hop
                    .previous()
                    .last()
                    .is_some_and(|from| allowed_manifest_redirect(from, hop.url(), smoke_mode))
            {
                hop.follow()
            } else {
                hop.error("update manifest redirect rejected")
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_redirects_allow_github_asset_delivery_but_not_unchecked_hops() {
        let initial = Url::parse(crate::updater::ENDPOINT).unwrap();
        let tag = initial
            .join("/iarnvidr/muninn/releases/download/v0.2.34/latest.json")
            .unwrap();
        assert!(allowed_manifest_redirect(&initial, &tag, false));
        for host in [
            "release-assets.githubusercontent.com",
            "objects.githubusercontent.com",
            "github-releases.githubusercontent.com",
        ] {
            let asset = Url::parse(&format!("https://{host}/opaque?signature=fixture")).unwrap();
            assert!(allowed_manifest_redirect(&tag, &asset, false));
        }
        for target in [
            "https://github.com/other/repo/releases/download/v1.0.0/latest.json",
            "https://github.com/iarnvidr/muninn/releases/download/v1.0.0/archive.tar.gz",
            "https://arbitrary.example/latest.json",
            "https://release-assets.githubusercontent.com.example/latest.json",
            "https://release-assets.githubusercontent.com:8443/latest.json",
            "https://user@release-assets.githubusercontent.com/latest.json",
            "http://release-assets.githubusercontent.com/latest.json",
            "http://127.0.0.1:8000/latest.json",
        ] {
            assert!(!allowed_manifest_redirect(
                &tag,
                &Url::parse(target).unwrap(),
                false
            ));
        }
        let smoke = Url::parse("http://127.0.0.1:8000/manifest").unwrap();
        assert!(allowed_manifest_redirect(
            &smoke,
            &smoke.join("/latest.json").unwrap(),
            true
        ));
        let other_port = Url::parse("http://127.0.0.1:8001/latest.json").unwrap();
        assert!(!allowed_manifest_redirect(&smoke, &other_port, true));
    }
}
