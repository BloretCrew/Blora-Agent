// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_types::update::UpdateChannel;
use semver::Version;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiRelease {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub assets: Vec<ApiAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiAsset {
    pub name: String,
    #[serde(default)]
    pub browser_download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseCandidate {
    pub version: String,
    pub tag_name: String,
    pub html_url: String,
    pub body: String,
    pub channel: UpdateChannel,
}

impl ReleaseCandidate {
    pub fn from_api(release: &ApiRelease, channel: UpdateChannel) -> Option<Self> {
        if release.draft {
            return None;
        }
        let version = parse_tag_version(&release.tag_name)?;
        match channel {
            UpdateChannel::Stable => {
                if release.prerelease || !version.pre.is_empty() {
                    return None;
                }
            }
            UpdateChannel::Beta => {}
        }
        Some(Self {
            version: version.to_string(),
            tag_name: release.tag_name.clone(),
            html_url: release.html_url.clone(),
            body: release.body.clone(),
            channel,
        })
    }
}

pub fn strip_v(tag: &str) -> &str {
    tag.trim().strip_prefix('v').unwrap_or(tag.trim())
}

pub fn parse_tag_version(tag: &str) -> Option<Version> {
    Version::parse(strip_v(tag)).ok()
}

/// Select the highest semver release in `channel` that is strictly newer than `current_version`.
pub fn select_release(
    releases: &[ApiRelease],
    channel: UpdateChannel,
    current_version: &str,
) -> Option<ReleaseCandidate> {
    let current = parse_tag_version(current_version)?;
    let mut best: Option<(Version, ReleaseCandidate)> = None;
    for release in releases {
        let Some(candidate) = ReleaseCandidate::from_api(release, channel) else {
            continue;
        };
        let Ok(candidate_ver) = Version::parse(&candidate.version) else {
            continue;
        };
        if candidate_ver <= current {
            continue;
        }
        match &best {
            None => best = Some((candidate_ver, candidate)),
            Some((existing, _)) if candidate_ver > *existing => {
                best = Some((candidate_ver, candidate));
            }
            _ => {}
        }
    }
    best.map(|(_, candidate)| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, draft: bool) -> ApiRelease {
        ApiRelease {
            tag_name: tag.to_owned(),
            draft,
            prerelease,
            html_url: format!("https://github.com/x/y/releases/tag/{tag}"),
            body: String::new(),
            assets: vec![],
        }
    }

    #[test]
    fn stable_channel_skips_prereleases_and_drafts() {
        let list = vec![
            release("v27.0.0-beta.5", true, false),
            release("v27.0.0-beta.10", true, false),
            release("v26.0.0", false, false),
            release("v27.1.0", false, true),
        ];
        let picked = select_release(&list, UpdateChannel::Stable, "25.0.0").unwrap();
        assert_eq!(picked.version, "26.0.0");
        assert!(select_release(&list, UpdateChannel::Stable, "27.0.0-beta.5").is_none());
    }

    #[test]
    fn beta_channel_uses_semver_order_and_strictly_newer() {
        let list = vec![
            release("v27.0.0-beta.5", true, false),
            release("v27.0.0-beta.10", true, false),
            release("v27.0.0", false, false),
        ];
        assert_eq!(
            select_release(&list, UpdateChannel::Beta, "27.0.0-beta.5")
                .unwrap()
                .version,
            "27.0.0"
        );
        assert_eq!(
            select_release(&list[..2], UpdateChannel::Beta, "27.0.0-beta.5")
                .unwrap()
                .version,
            "27.0.0-beta.10"
        );
    }
}
