// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{Result, UpdateError, bin_name, desktop_bin_name};

const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_FILES: usize = 4096;

pub fn find_digest_in_sums(sums: &str, filename: &str) -> Option<String> {
    for line in sums.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rest = line.strip_prefix('*').unwrap_or(line);
        let mut parts = rest.split_whitespace();
        let digest = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == filename && valid_sha256_hex(digest) {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_relative(path: &Path) -> bool {
    if path.is_absolute() || path.as_os_str().is_empty() {
        return false;
    }
    let raw = path.to_string_lossy();
    if raw.contains('\\') || raw.contains('\0') {
        return false;
    }
    path.components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        && path
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
}

fn normalize_entry_path(name: &str) -> PathBuf {
    let trimmed = name.trim_start_matches("./");
    PathBuf::from(trimmed)
}

pub fn unpack_and_verify(
    archive: &Path,
    dest: &Path,
    desktop_lifecycle: bool,
    expected_version: &str,
) -> Result<()> {
    let name = archive.to_string_lossy();
    if name.ends_with(".zip") {
        unpack_zip(archive, dest)?;
    } else {
        unpack_tar_gz(archive, dest)?;
    }

    if desktop_lifecycle {
        verify_desktop_tree(dest, expected_version)
    } else {
        verify_cli_tree(dest)
    }
}

fn verify_desktop_tree(dest: &Path, expected_version: &str) -> Result<()> {
    let manifest_path = dest.join("blora-release.json");
    let manifest = blora_desktop::release::read_manifest(dest, &manifest_path)
        .map_err(|e| UpdateError::InvalidPackage(format!("桌面 manifest 读取失败：{e:?}")))?;
    if manifest.version != expected_version {
        return Err(UpdateError::InvalidPackage(format!(
            "manifest 版本 {} 与目标 {expected_version} 不一致",
            manifest.version
        )));
    }
    blora_desktop::release::verify_release(dest, &manifest)
        .map_err(|e| UpdateError::InvalidPackage(format!("桌面文件清单校验失败：{e:?}")))?;
    // `lifecycle::update` expects a source dir that includes blora-release.json; keep it.
    Ok(())
}

fn verify_cli_tree(dest: &Path) -> Result<()> {
    let direct = dest.join(bin_name());
    let nested = dest.join("bin").join(bin_name());
    let source = if direct.is_file() {
        direct
    } else if nested.is_file() {
        nested
    } else {
        return Err(UpdateError::InvalidPackage(format!(
            "归档中缺少可执行文件 {}",
            bin_name()
        )));
    };
    let bin_dir = dest.join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let target = bin_dir.join(bin_name());
    if source != target {
        std::fs::copy(&source, &target)?;
        let _ = std::fs::remove_file(&source);
    }
    make_executable(&target)?;
    // Reject unexpected top-level leftovers beyond a harmless manifest.
    let entries: Vec<_> = std::fs::read_dir(dest)?.filter_map(|e| e.ok()).collect();
    if entries.len() > 2 {
        return Err(UpdateError::InvalidPackage(
            "归档包含未预期的多余条目".into(),
        ));
    }
    Ok(())
}

fn unpack_tar_gz(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    let entries = tar
        .entries()
        .map_err(|e| UpdateError::InvalidPackage(format!("tar 读取失败：{e}")))?;
    let mut total = 0u64;
    let mut count = 0usize;
    let mut seen = BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(|e| UpdateError::InvalidPackage(format!("tar 条目错误：{e}")))?;
        count += 1;
        if count > MAX_FILES {
            return Err(UpdateError::InvalidPackage("归档文件数量过多".into()));
        }
        let kind = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|e| UpdateError::InvalidPackage(format!("tar 路径读取失败：{e}")))?
            .into_owned();
        if !safe_relative(&raw_path) {
            return Err(UpdateError::InvalidPackage(format!(
                "tar 包含不安全路径：{}",
                raw_path.display()
            )));
        }
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(UpdateError::InvalidPackage(format!(
                "tar 包含链接或特殊文件：{}",
                raw_path.display()
            )));
        }
        let rel = normalize_entry_path(&raw_path.to_string_lossy());
        if !seen.insert(rel.clone()) {
            return Err(UpdateError::InvalidPackage(format!(
                "重复条目：{}",
                rel.display()
            )));
        }
        let size = entry.size();
        total = total.saturating_add(size);
        if total > MAX_UNPACKED_BYTES {
            return Err(UpdateError::InvalidPackage("解压后总大小超出限制".into()));
        }
        let out = dest.join(&rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut limited = entry.take(size);
        std::io::copy(&mut limited, &mut File::create(&out)?)?;
        make_executable(&out)?;
    }
    Ok(())
}

fn unpack_zip(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| UpdateError::InvalidPackage(format!("zip 打开失败：{e}")))?;
    if zip.len() > MAX_FILES {
        return Err(UpdateError::InvalidPackage("zip 文件数量过多".into()));
    }
    let mut total = 0u64;
    let mut seen = BTreeSet::new();
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| UpdateError::InvalidPackage(format!("zip 条目错误：{e}")))?;
        if entry.is_symlink() {
            return Err(UpdateError::InvalidPackage("zip 包含符号链接".into()));
        }
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| UpdateError::InvalidPackage("zip 包含不安全路径".into()))?;
        let rel = normalize_entry_path(&enclosed.to_string_lossy());
        if !safe_relative(&rel) {
            return Err(UpdateError::InvalidPackage(format!(
                "zip 包含不安全路径：{enclosed:?}"
            )));
        }
        if entry.is_dir() {
            continue;
        }
        if !seen.insert(rel.clone()) {
            return Err(UpdateError::InvalidPackage(format!(
                "重复条目：{}",
                rel.display()
            )));
        }
        total = total.saturating_add(entry.size());
        if total > MAX_UNPACKED_BYTES {
            return Err(UpdateError::InvalidPackage("解压后总大小超出限制".into()));
        }
        let out = dest.join(&rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::io::copy(&mut entry, &mut File::create(&out)?)?;
        make_executable(&out)?;
    }
    Ok(())
}

fn make_executable(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

pub fn smoke_test_binary(binary: &Path, expected_version: &str) -> Result<()> {
    smoke_test_with_timeout(binary, expected_version, Duration::from_secs(15))
}

pub fn smoke_test_with_timeout(
    binary: &Path,
    expected_version: &str,
    timeout: Duration,
) -> Result<()> {
    let _ = desktop_bin_name;
    let metadata = std::fs::symlink_metadata(binary)
        .map_err(|_| UpdateError::InvalidPackage("暂存二进制不存在".into()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(UpdateError::InvalidPackage("暂存二进制不是普通文件".into()));
    }
    make_executable(binary)?;
    let mut command = Command::new(binary);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", binary.parent().unwrap_or_else(|| Path::new("/tmp")));
    if let Ok(path) = std::env::var("PATH") {
        command.env("PATH", path);
    }
    if let Ok(home) = std::env::var("HOME") {
        command.env("HOME", home);
    }
    let mut child = command
        .spawn()
        .map_err(|e| UpdateError::InvalidPackage(format!("无法执行 smoke test：{e}")))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut stdout);
                }
                if !status.success() {
                    return Err(UpdateError::InvalidPackage(format!(
                        "smoke test 退出码非零：{status}"
                    )));
                }
                let wanted = expected_version.trim_start_matches('v');
                if !stdout.contains(wanted) {
                    return Err(UpdateError::InvalidPackage(format!(
                        "smoke test 版本不匹配：期望 {wanted}，输出 {stdout:?}"
                    )));
                }
                return Ok(());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(UpdateError::InvalidPackage("smoke test 超时".into()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(UpdateError::Io(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn finds_digest_in_standard_sha256sums_format() {
        let sums = "b5c66ff4d78774cd775774eb740ca749e2cde47a27a0ca01ca17380a6922ff58  blora-1.0.0-linux-x86_64.tar.gz\n";
        assert_eq!(
            find_digest_in_sums(sums, "blora-1.0.0-linux-x86_64.tar.gz").as_deref(),
            Some("b5c66ff4d78774cd775774eb740ca749e2cde47a27a0ca01ca17380a6922ff58")
        );
        assert!(find_digest_in_sums(sums, "other.tar.gz").is_none());
    }

    #[test]
    fn rejects_tar_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("evil.tar.gz");
        {
            let file = File::create(&archive_path).unwrap();
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            let payload = b"evil";
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            // Build header manually with traversal name bytes.
            header.as_mut_bytes()[..7].copy_from_slice(b"../evil");
            header.set_cksum();
            builder.append(&header, &payload[..]).unwrap();
            builder.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let err = unpack_tar_gz(&archive_path, &dest).unwrap_err();
        assert!(err.to_string().contains("不安全路径"), "{err}");
    }

    #[test]
    fn unpacks_cli_tar_gz_and_smoke_tests_version_script() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("blora-9.9.9-linux-x86_64.tar.gz");
        {
            let file = File::create(&archive_path).unwrap();
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(enc);
            #[cfg(unix)]
            let content = b"#!/bin/sh\necho blora 9.9.9\n";
            #[cfg(windows)]
            let content = b"blora 9.9.9";
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, bin_name(), &content[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        unpack_and_verify(&archive_path, &dest, false, "9.9.9").unwrap();
        #[cfg(unix)]
        smoke_test_binary(&dest.join("bin").join(bin_name()), "9.9.9").unwrap();
    }

    #[test]
    fn zip_roundtrip_rejects_zip_slip() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("evil.zip");
        {
            let file = File::create(&archive_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
            zip.start_file("../escape.exe", opts).unwrap();
            zip.write_all(b"bad").unwrap();
            zip.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        assert!(unpack_zip(&archive_path, &dest).is_err());
    }
}
