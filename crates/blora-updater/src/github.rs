// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::state::{StateStore, atomic_write_bytes};
use crate::version::ApiRelease;
use crate::{Result, UpdateError, now_secs};

const MAX_RELEASES_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SUMS_BYTES: u64 = 1024 * 1024;

#[derive(Clone)]
pub struct GithubClient {
    pub repo: String,
    pub api_base: String,
    token: Option<String>,
}

impl GithubClient {
    pub fn new(repo: String, api_base: String) -> Self {
        Self {
            repo,
            api_base: api_base.trim_end_matches('/').to_owned(),
            token: resolve_token(),
        }
    }

    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token;
        self
    }

    pub fn list_releases(
        &self,
        home: &Path,
        ttl_secs: u64,
        force_network: bool,
    ) -> Result<(Vec<ApiRelease>, Option<u64>)> {
        let store = StateStore::new(home.to_path_buf());
        if !force_network {
            if let Some((list, _)) = store.load_cached_releases(ttl_secs) {
                return Ok((list, None));
            }
        }
        if let Some((list, _)) = store.load_cached_releases(ttl_secs) {
            // Network forced; still use ETag to avoid counting a 304 against quota.
            let etag = store.load_cached_etag();
            match self.fetch_releases(etag.as_deref())? {
                FetchOutcome::NotModified(reset) => {
                    store.touch_cached_etag()?;
                    return Ok((list, reset));
                }
                FetchOutcome::Body(body, new_etag, reset) => {
                    store.save_cached_releases(&body, new_etag)?;
                    let list = serde_json::from_str::<Vec<ApiRelease>>(&body)
                        .map_err(|e| UpdateError::Http(format!("invalid releases JSON: {e}")))?;
                    return Ok((list, reset));
                }
            }
        }

        match self.fetch_releases(None)? {
            FetchOutcome::NotModified(_) => {
                if let Some((list, _)) = store.load_cached_releases(0) {
                    return Ok((list, None));
                }
                Err(UpdateError::Http(
                    "unexpected 304 without cached body".into(),
                ))
            }
            FetchOutcome::Body(body, etag, reset) => {
                store.save_cached_releases(&body, etag)?;
                let list = serde_json::from_str::<Vec<ApiRelease>>(&body)
                    .map_err(|e| UpdateError::Http(format!("invalid releases JSON: {e}")))?;
                Ok((list, reset))
            }
        }
    }

    fn fetch_releases(&self, etag: Option<&str>) -> Result<FetchOutcome> {
        let url = format!("{}/repos/{}/releases?per_page=30", self.api_base, self.repo);
        let agent = build_agent();
        let mut request = agent
            .get(&url)
            .set("Accept", "application/vnd.github+json")
            .set(
                "User-Agent",
                &format!("blora-updater/{}", env!("CARGO_PKG_VERSION")),
            )
            .set("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        if let Some(etag) = etag {
            request = request.set("If-None-Match", etag);
        }
        match request.call() {
            Ok(response) => {
                let reset = response
                    .header("X-RateLimit-Reset")
                    .and_then(|v| v.parse::<u64>().ok());
                if response.status() == 304 {
                    return Ok(FetchOutcome::NotModified(reset));
                }
                let new_etag = response.header("ETag").map(str::to_owned);
                let mut body = String::new();
                response
                    .into_reader()
                    .take(MAX_RELEASES_BYTES + 1)
                    .read_to_string(&mut body)
                    .map_err(|e| UpdateError::Http(format!("read releases body: {e}")))?;
                if body.len() as u64 > MAX_RELEASES_BYTES {
                    return Err(UpdateError::Http("releases response too large".into()));
                }
                Ok(FetchOutcome::Body(body, new_etag, reset))
            }
            Err(ureq::Error::Status(304, _)) => Ok(FetchOutcome::NotModified(None)),
            Err(ureq::Error::Status(status, response)) => {
                let remaining = response.header("X-RateLimit-Remaining");
                let reset = response
                    .header("X-RateLimit-Reset")
                    .and_then(|v| v.parse::<u64>().ok());
                if (status == 403 || status == 429) && remaining == Some(&"0") {
                    let reset = reset.unwrap_or_else(|| now_secs() + 3600);
                    return Err(UpdateError::RateLimited(reset));
                }
                if status == 401
                    || (status == 403 && self.token.is_some() && remaining != Some(&"0"))
                {
                    // Invalid or revoked token: retry anonymously once.
                    let mut anon = self.clone();
                    anon.token = None;
                    return anon.fetch_releases(etag);
                }
                Err(UpdateError::Http(format!(
                    "GitHub API returned HTTP {status}"
                )))
            }
            Err(error) => Err(UpdateError::Http(error.to_string())),
        }
    }

    fn release_download_url(&self, download_base: Option<&str>, tag: &str, file: &str) -> String {
        let base = download_base
            .map(str::to_owned)
            .unwrap_or_else(|| format!("https://github.com/{}/releases/download", self.repo));
        format!("{}/{}/{}", base.trim_end_matches('/'), tag, file)
    }

    pub fn download_sha256sums(
        &self,
        _home: &Path,
        tag: &str,
        download_base: Option<&str>,
    ) -> Result<String> {
        let url = self.release_download_url(download_base, tag, "SHA256SUMS.txt");
        let body = self.download_to_bytes(&url, MAX_SUMS_BYTES)?;
        String::from_utf8(body)
            .map_err(|_| UpdateError::InvalidPackage("SHA256SUMS.txt 非 UTF-8".into()))
    }

    pub fn download_asset(
        &self,
        home: &Path,
        tag: &str,
        asset_name: &str,
        download_base: Option<&str>,
    ) -> Result<PathBuf> {
        let dir = home.join("updates").join("downloads");
        std::fs::create_dir_all(&dir)?;
        let safe_tag = sanitize_component(tag)?;
        let safe_name = sanitize_component(asset_name)?;
        let dest = dir.join(format!("{safe_tag}-{safe_name}"));
        let tmp = dir.join(format!(
            ".{safe_tag}-{safe_name}.{}.part",
            std::process::id()
        ));
        let url = self.release_download_url(download_base, tag, asset_name);
        let body = self.download_to_bytes(&url, MAX_ASSET_BYTES)?;
        atomic_write_bytes(&tmp, &body, false)?;
        std::fs::rename(&tmp, &dest).or_else(|_| {
            if dest.is_file() {
                let _ = std::fs::remove_file(&tmp);
                Ok(())
            } else {
                Err(std::io::Error::other("rename asset failed"))
            }
        })?;
        Ok(dest)
    }

    fn download_to_bytes(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let agent = build_agent();
        let mut current = url::Url::parse(url).map_err(|e| UpdateError::Http(e.to_string()))?;
        let initial_origin = origin_key(&current);
        for _ in 0..=8 {
            let mut request = agent.get(current.as_str()).set(
                "User-Agent",
                &format!("blora-updater/{}", env!("CARGO_PKG_VERSION")),
            );
            // Bearer credentials only go to the configured API host, never asset hosts/CDNs.
            if origin_key(&current) == origin_key_from_base(&self.api_base) {
                if let Some(token) = &self.token {
                    request = request.set("Authorization", &format!("Bearer {token}"));
                }
            }
            let response = match request.call() {
                Ok(resp) => resp,
                Err(ureq::Error::Status(code, _)) => {
                    return Err(UpdateError::Http(format!(
                        "download {url} returned HTTP {code}"
                    )));
                }
                Err(err) => return Err(UpdateError::Http(format!("download {url}: {err}"))),
            };
            let status = response.status();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let location = response
                    .header("Location")
                    .ok_or_else(|| UpdateError::Http("redirect without Location".into()))?;
                current = current
                    .join(location)
                    .map_err(|e| UpdateError::Http(format!("bad redirect URL: {e}")))?;
                let _ = initial_origin;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(UpdateError::Http(format!(
                    "download returned HTTP {status}"
                )));
            }
            if let Some(len) = response
                .header("Content-Length")
                .and_then(|v| v.parse::<u64>().ok())
            {
                if len > max_bytes {
                    return Err(UpdateError::InvalidPackage("下载文件超过大小限制".into()));
                }
            }
            let mut limited = response.into_reader().take(max_bytes + 1);
            let mut buf = Vec::new();
            limited
                .read_to_end(&mut buf)
                .map_err(|e| UpdateError::Http(format!("读取下载内容失败：{e}")))?;
            if buf.len() as u64 > max_bytes {
                return Err(UpdateError::InvalidPackage("下载文件超过大小限制".into()));
            }
            return Ok(buf);
        }
        Err(UpdateError::Http("redirect limit exceeded (8 hops)".into()))
    }
}

enum FetchOutcome {
    Body(String, Option<String>, Option<u64>),
    NotModified(Option<u64>),
}

fn resolve_token() -> Option<String> {
    for key in [
        "BLORA_UPDATE_GITHUB_TOKEN",
        "BLORA_GITHUB_TOKEN",
        "GITHUB_TOKEN",
        "GH_TOKEN",
    ] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn build_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .redirects(0)
        .try_proxy_from_env(true)
        .build()
}

fn origin_key(url: &url::Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_owned(),
        url.host_str().unwrap_or_default().to_owned(),
        url.port(),
    )
}

fn origin_key_from_base(base: &str) -> (String, String, Option<u16>) {
    url::Url::parse(base)
        .map(|u| origin_key(&u))
        .unwrap_or_default()
}

fn sanitize_component(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.contains('/')
        || value.contains('\\')
        || value.contains("..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+' | b'='))
    {
        return Err(UpdateError::InvalidPackage(format!(
            "非法文件名片段：{value}"
        )));
    }
    Ok(value)
}
