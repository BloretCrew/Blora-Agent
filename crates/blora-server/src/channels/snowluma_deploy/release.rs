// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Fetch SnowLuma release metadata and verified release assets.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

pub(crate) const DEFAULT_GITHUB_REPO: &str = "SnowLuma/SnowLuma";
pub(crate) const DEFAULT_RELEASE_BASE: &str =
    "https://github.com/SnowLuma/SnowLuma/releases/download";
pub(crate) const DEFAULT_API_BASE: &str = "https://api.github.com";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReleaseAsset {
    pub name: String,
    pub size: u64,
    pub download_url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub html_url: String,
    pub prerelease: bool,
    pub assets: Vec<ReleaseAsset>,
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("{digest:x}")
}

pub(crate) fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn http_get_bytes(url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .redirects(5)
        .user_agent("Blora-Agent-SnowLuma-Installer")
        .build();
    let resp = agent
        .get(url)
        .set("Accept", "application/vnd.github+json, application/json")
        .call()
        .map_err(|e| format!("请求发布信息失败 ({url}): {e}"))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取发布内容失败: {e}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err("下载内容超过大小上限".to_owned());
    }
    Ok(bytes)
}

fn apply_mirror(url: &str, mirror: Option<&str>) -> String {
    let Some(mirror) = mirror.map(str::trim).filter(|s| !s.is_empty()) else {
        return url.to_owned();
    };
    let mirror = mirror.trim_end_matches('/');
    if mirror == url.trim_end_matches('/') {
        return url.to_owned();
    }
    if url.starts_with("https://github.com/") || url.starts_with("https://api.github.com/") {
        format!("{mirror}/{}", url.trim_start_matches("https://"))
    } else {
        url.to_owned()
    }
}

pub(crate) fn target_triple_for(os: &str, arch: &str) -> Option<(&'static str, bool)> {
    match (os, arch) {
        ("linux", "x86_64") => Some(("linux-x64", true)),
        ("linux", "aarch64") => Some(("linux-arm64", true)),
        ("windows", "x86_64") => Some(("win-x64", false)),
        _ => None,
    }
}

pub(crate) fn pick_asset<'a>(
    assets: &'a [ReleaseAsset],
    version: &str,
    os: &str,
    arch: &str,
    flavor: &str,
) -> Option<&'a ReleaseAsset> {
    let (triple, _) = target_triple_for(os, arch)?;
    let lite = matches!(flavor.trim().to_ascii_lowercase().as_str(), "lite");
    let ext = if os == "windows" { "zip" } else { "tar.gz" };
    let suffix = if lite {
        format!("-{triple}-lite.{ext}")
    } else {
        format!("-{triple}.{ext}")
    };
    let exact = format!("SnowLuma-{version}{suffix}");
    assets
        .iter()
        .find(|a| a.name == exact)
        .or_else(|| assets.iter().find(|a| a.name.ends_with(&suffix)))
}

fn parse_checksums(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        if let (Some(hash), Some(name)) = (parts.next(), parts.next()) {
            let name = name.trim_start_matches('*').trim_start_matches("./");
            if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                map.insert(name.to_owned(), hash.to_ascii_lowercase());
            }
        }
    }
    map
}

pub(crate) fn fetch_release(
    version: Option<&str>,
    mirror: Option<&str>,
    api_base: Option<&str>,
    release_base: Option<&str>,
) -> Result<ReleaseInfo, String> {
    let requested = version
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != "latest");
    let api_base = api_base
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_API_BASE)
        .trim_end_matches('/');
    let release_base = release_base
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_RELEASE_BASE)
        .trim_end_matches('/');

    let mut assets: Vec<ReleaseAsset> = Vec::new();
    let tag_name: String;
    let html_url: String;
    let prerelease: bool;

    let release_json_url = match requested {
        Some(v) => {
            let tag = if v.starts_with('v') {
                v.to_owned()
            } else {
                format!("v{v}")
            };
            format!("{release_base}/{tag}/release.json")
        }
        None => {
            let tag = "latest".to_owned();
            format!("{api_base}/repos/{DEFAULT_GITHUB_REPO}/releases/{tag}")
        }
    };
    let meta_url = apply_mirror(&release_json_url, mirror);
    let meta_bytes = http_get_bytes(&meta_url, 16 * 1024 * 1024)?;

    let value: serde_json::Value =
        serde_json::from_slice(&meta_bytes).map_err(|e| format!("解析 release.json 失败: {e}"))?;
    tag_name = value
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    if tag_name.is_empty() {
        return Err("发布元数据缺少 tag_name".to_owned());
    }
    html_url = value
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    prerelease = value
        .get("prerelease")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    let raw_assets = value
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut checksums = std::collections::HashMap::new();

    for item in &raw_assets {
        let name = item
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let size = item
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let raw_url = item
            .get("browser_download_url")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{release_base}/{tag_name}/{name}"));
        let download_url = apply_mirror(&raw_url, mirror);
        let digest = item
            .get("digest")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim_start_matches("sha256:")
            .to_ascii_lowercase();
        assets.push(ReleaseAsset {
            name,
            size,
            download_url,
            sha256: digest,
        });
    }

    if assets.iter().any(|a| a.sha256.len() != 64) {
        let checksum_url = apply_mirror(
            &format!("{release_base}/{tag_name}/checksums.sha256"),
            mirror,
        );
        if let Ok(bytes) = http_get_bytes(&checksum_url, 1024 * 1024)
            && let Ok(text) = String::from_utf8(bytes)
        {
            checksums = parse_checksums(&text);
        }
        for asset in &mut assets {
            if asset.sha256.len() != 64 {
                if let Some(sum) = checksums.get(&asset.name) {
                    asset.sha256 = sum.clone();
                }
            }
        }
    }

    Ok(ReleaseInfo {
        version: tag_name.trim_start_matches('v').to_owned(),
        tag_name,
        html_url,
        prerelease,
        assets,
    })
}

pub(crate) fn download_verified(
    asset: &ReleaseAsset,
    dest_path: &Path,
    mirror: Option<&str>,
    cancel: &dyn Fn() -> bool,
) -> Result<String, String> {
    if asset.sha256.len() != 64 {
        return Err(format!("发布包 {} 缺少 SHA-256 摘要，拒绝下载", asset.name));
    }
    let part = dest_path.with_extension("part");
    if let Some(parent) = part.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建下载目录失败: {e}"))?;
    }
    let url = apply_mirror(&asset.download_url, mirror);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout(Duration::from_secs(1800))
        .redirects(5)
        .user_agent("Blora-Agent-SnowLuma-Installer")
        .build();
    let resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("下载 SnowLuma 发布包失败 ({url}): {e}"))?;
    let mut reader = resp.into_reader();
    let mut file = File::create(&part).map_err(|e| format!("创建下载临时文件失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel() {
            let _ = fs::remove_file(&part);
            return Err("安装任务已取消".to_owned());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("读取发布包流失败: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入发布包失败: {e}"))?;
        hasher.update(&buf[..n]);
    }
    file.sync_all()
        .map_err(|e| format!("同步下载文件失败: {e}"))?;
    drop(file);
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(&asset.sha256) {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "SnowLuma 发布包 SHA-256 校验失败（期望 {}，实际 {actual}）",
            asset.sha256
        ));
    }
    let _ = hex_sha256(b"");
    fs::rename(&part, dest_path).map_err(|e| format!("保存发布包失败: {e}"))?;
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_matching_asset() {
        let assets = vec![
            ReleaseAsset {
                name: "SnowLuma-v2.4.2-linux-x64.tar.gz".into(),
                size: 1,
                download_url: "https://example.com/a".into(),
                sha256: "a".repeat(64),
            },
            ReleaseAsset {
                name: "SnowLuma-v2.4.2-linux-x64-lite.tar.gz".into(),
                size: 1,
                download_url: "https://example.com/b".into(),
                sha256: "b".repeat(64),
            },
        ];
        assert_eq!(
            pick_asset(&assets, "v2.4.2", "linux", "x86_64", "full")
                .unwrap()
                .name,
            "SnowLuma-v2.4.2-linux-x64.tar.gz"
        );
        assert_eq!(
            pick_asset(&assets, "2.4.2", "linux", "x86_64", "lite")
                .unwrap()
                .name,
            "SnowLuma-v2.4.2-linux-x64-lite.tar.gz"
        );
        assert!(pick_asset(&assets, "2.4.2", "macos", "aarch64", "full").is_none());
    }
}
