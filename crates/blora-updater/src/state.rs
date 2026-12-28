// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::version::ReleaseCandidate;
use crate::{Result, UpdateError, now_secs};
use blora_types::update::{UpdateChannel, UpdateConfig, UpdateRuntimeState};

pub struct StateStore {
    home: PathBuf,
}

impl StateStore {
    pub fn new(home: PathBuf) -> Self {
        Self { home }
    }

    pub fn updates_dir(&self) -> PathBuf {
        self.home.join("updates")
    }

    pub fn config_path(&self) -> PathBuf {
        self.home.join("update.json")
    }

    pub fn state_path(&self) -> PathBuf {
        self.updates_dir().join("state.json")
    }

    pub fn cache_path(&self) -> PathBuf {
        self.updates_dir().join("release-cache.json")
    }

    pub fn active_path(&self) -> PathBuf {
        self.updates_dir().join("active.json")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.updates_dir().join("update.lock")
    }

    pub fn load_config(&self) -> UpdateConfig {
        std::fs::read(self.config_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, config: &UpdateConfig) -> Result<()> {
        atomic_write_json(&self.config_path(), config, true)
    }

    pub fn load_runtime(&self) -> UpdateRuntimeState {
        std::fs::read(self.state_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save_runtime(&self, runtime: &UpdateRuntimeState) -> Result<()> {
        atomic_write_json(&self.state_path(), runtime, false)
    }

    pub fn try_lock(&self) -> Result<Option<File>> {
        std::fs::create_dir_all(self.updates_dir())?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.lock_path())?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(_) => Ok(None),
        }
    }

    pub fn lock_blocking(&self, timeout: Duration) -> Result<File> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(file) = self.try_lock()? {
                return Ok(file);
            }
            if Instant::now() >= deadline {
                return Err(UpdateError::Busy);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn load_cached_releases(
        &self,
        ttl_secs: u64,
    ) -> Option<(Vec<crate::version::ApiRelease>, Option<String>)> {
        let bytes = std::fs::read(self.cache_path()).ok()?;
        let cache: CachedReleases = serde_json::from_slice(&bytes).ok()?;
        let now = now_secs();
        if cache.fetched_at > now.saturating_add(300) {
            // Clock moved backwards; do not trust stale future timestamp.
            return None;
        }
        if now.saturating_sub(cache.fetched_at) > ttl_secs {
            return None;
        }
        serde_json::from_str(&cache.body)
            .ok()
            .map(|list| (list, cache.etag))
    }

    pub fn load_cached_etag(&self) -> Option<String> {
        let bytes = std::fs::read(self.cache_path()).ok()?;
        let cache: CachedReleases = serde_json::from_slice(&bytes).ok()?;
        cache.etag
    }

    pub fn save_cached_releases(&self, body: &str, etag: Option<String>) -> Result<()> {
        let cache = CachedReleases {
            fetched_at: now_secs(),
            etag,
            body: body.to_owned(),
        };
        atomic_write_json(&self.cache_path(), &cache, false)
    }

    pub fn touch_cached_etag(&self) -> Result<()> {
        if let Some((list, etag)) = self.read_cache_any() {
            if let Ok(body) = serde_json::to_string(&list) {
                self.save_cached_releases(&body, etag)?;
            }
        }
        Ok(())
    }

    fn read_cache_any(&self) -> Option<(Vec<crate::version::ApiRelease>, Option<String>)> {
        let bytes = std::fs::read(self.cache_path()).ok()?;
        let cache: CachedReleases = serde_json::from_slice(&bytes).ok()?;
        let list = serde_json::from_str(&cache.body).ok()?;
        Some((list, cache.etag))
    }

    pub fn save_candidate_cache(
        &self,
        candidate: &ReleaseCandidate,
        channel: UpdateChannel,
    ) -> Result<()> {
        let cache = CandidateCache {
            version: candidate.version.clone(),
            channel,
            candidate: candidate.clone(),
        };
        atomic_write_json(
            &self.updates_dir().join(format!("candidate-{channel}.json")),
            &cache,
            false,
        )
    }

    pub fn load_cached_candidate(
        &self,
        version: &str,
        channel: UpdateChannel,
    ) -> Result<Option<ReleaseCandidate>> {
        let path = self.updates_dir().join(format!("candidate-{channel}.json"));
        let Some(bytes) = std::fs::read(path).ok() else {
            return Ok(None);
        };
        let cache: CandidateCache = serde_json::from_slice(&bytes)?;
        Ok((cache.version == version).then_some(cache.candidate))
    }

    /// Pointer read by npm `bin/blora.js` wrapper version 2.
    pub fn read_active_pointer(&self) -> Option<ActivePointer> {
        let bytes = std::fs::read(self.active_path()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn write_active_pointer(&self, current: &str, previous: Option<String>) -> Result<()> {
        let pointer = ActivePointer {
            current: current.to_owned(),
            previous,
        };
        atomic_write_json(&self.active_path(), &pointer, false)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActivePointer {
    pub current: String,
    #[serde(default)]
    pub previous: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedReleases {
    fetched_at: u64,
    #[serde(default)]
    etag: Option<String>,
    body: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CandidateCache {
    version: String,
    channel: UpdateChannel,
    candidate: ReleaseCandidate,
}

pub fn atomic_write_json(path: &Path, value: &impl serde::Serialize, private: bool) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    atomic_write_bytes(path, &bytes, private)
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| UpdateError::Io(std::io::Error::other("path has no parent")))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("state"),
        std::process::id(),
        now_secs()
    ));
    {
        let mut options = OpenOptions::new();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if private { 0o600 } else { 0o644 });
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    replace_file(&tmp, path)?;
    Ok(())
}

pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        match std::fs::rename(from, to) {
            Ok(()) => Ok(()),
            Err(err) if to.exists() => {
                let backup =
                    to.with_extension(format!("old-{}-{}", std::process::id(), now_secs()));
                std::fs::rename(to, &backup)?;
                match std::fs::rename(from, to) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(backup);
                        Ok(())
                    }
                    Err(rename_err) => {
                        let _ = std::fs::rename(&backup, to);
                        Err(rename_err)
                    }
                }
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(windows))]
    std::fs::rename(from, to)
}
