// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Local temporary cache for daemon workspace media previews.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_CACHE_FILES: usize = 16;
const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Default)]
pub(in crate::right_panel) struct MediaCache {
    dir: Option<PathBuf>,
    entries: Vec<(PathBuf, PathBuf, u64)>,
    total: u64,
}

impl MediaCache {
    pub(in crate::right_panel) fn store(
        &mut self,
        key: &Path,
        bytes: &[u8],
    ) -> Result<PathBuf, String> {
        let extension = key
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("bin");
        let name = format!(
            "{:016x}-{}.{}",
            hash_bytes(key.to_string_lossy().as_bytes()) ^ hash_bytes(bytes),
            bytes.len(),
            extension
        );
        let dir = self.directory()?;
        let path = dir.join(name);
        if !path.exists() {
            std::fs::write(&path, bytes).map_err(|error| format!("无法缓存媒体文件：{error}"))?;
        }
        if let Some(position) = self
            .entries
            .iter()
            .position(|(existing, _, _)| existing == key)
        {
            let (_, old, old_len) = self.entries.remove(position);
            self.total = self.total.saturating_sub(old_len);
            if old != path {
                let _ = std::fs::remove_file(old);
            }
        }
        let len = bytes.len() as u64;
        self.entries.push((key.to_path_buf(), path.clone(), len));
        self.total = self.total.saturating_add(len);
        while self.entries.len() > MAX_CACHE_FILES
            || (self.total > MAX_CACHE_BYTES && self.entries.len() > 1)
        {
            let (_, old, old_len) = self.entries.remove(0);
            self.total = self.total.saturating_sub(old_len);
            let _ = std::fs::remove_file(old);
        }
        Ok(path)
    }

    pub(in crate::right_panel) fn clear(&mut self) {
        if let Some(dir) = self.dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
        self.entries.clear();
        self.total = 0;
    }

    fn directory(&mut self) -> Result<PathBuf, String> {
        if let Some(dir) = self.dir.as_ref() {
            return Ok(dir.clone());
        }
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("blora-tui-media-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|error| format!("无法创建媒体缓存目录：{error}"))?;
        self.dir = Some(dir.clone());
        Ok(dir)
    }
}

impl Drop for MediaCache {
    fn drop(&mut self) {
        self.clear();
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_reuses_and_cleans_cached_media() {
        let mut cache = MediaCache::default();
        let key = Path::new("assets/clip.mp4");
        let first = cache.store(key, b"first").unwrap();
        assert!(first.is_file());
        let second = cache.store(key, b"second").unwrap();
        assert_ne!(first, second);
        assert!(!first.exists());
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        let dir = cache.dir.clone().unwrap();
        drop(cache);
        assert!(!dir.exists());
    }
}
