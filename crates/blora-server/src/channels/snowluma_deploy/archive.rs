// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Safe extraction of SnowLuma release archives (`.tar.gz` and `.zip`).

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;

fn safe_relative(path: &Path) -> io::Result<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("压缩包包含不安全路径: {}", path.display()),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        clean.push(".");
    }
    Ok(clean)
}

/// Strip a single leading `./` or top-level directory wrapper so contents land in `dest`.
fn normalize_entry_path(entry_path: &Path, strip_single_root: bool) -> io::Result<PathBuf> {
    let clean = safe_relative(entry_path)?;
    if clean == Path::new(".") {
        return Ok(clean);
    }
    if !strip_single_root {
        return Ok(clean);
    }
    let mut comps = clean.components();
    let first = comps.next();
    match first {
        Some(Component::Normal(name)) if name == "." => {
            let rest: PathBuf = comps.as_path().to_path_buf();
            Ok(if rest.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                rest
            })
        }
        _ => Ok(clean),
    }
}

fn common_root_prefix(paths: &[PathBuf]) -> Option<String> {
    let first = paths
        .iter()
        .find(|p| !p.as_os_str().is_empty() && p.as_os_str() != ".")?;
    let root = first.components().next()?.as_os_str().to_str()?.to_owned();
    for p in paths {
        if p.as_os_str() == "." {
            continue;
        }
        let Some(first_comp) = p.components().next().map(|c| c.as_os_str()) else {
            continue;
        };
        if first_comp != root.as_str() {
            return None;
        }
    }
    Some(root)
}

fn strip_root(path: &Path, root: Option<&str>) -> PathBuf {
    let Some(root) = root else {
        return path.to_path_buf();
    };
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

pub(crate) fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    entry_limit: usize,
) -> io::Result<Vec<PathBuf>> {
    let meta = fs::metadata(archive_path)?;
    if meta.len() as usize > MAX_ARCHIVE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "压缩包超过大小上限",
        ));
    }
    if dest_dir.exists() {
        fs::remove_dir_all(dest_dir)?;
    }
    fs::create_dir_all(dest_dir)?;
    let lower = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut paths = Vec::new();
    if lower.ends_with(".zip") {
        let file = File::open(archive_path)?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("打开 zip 失败: {e}"))
        })?;
        for i in 0..zip.len() {
            let entry = zip.by_index(i).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("读取 zip 条目失败: {e}"),
                )
            })?;
            let raw = entry.enclosed_name().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("zip 条目路径不安全: {}", entry.name()),
                )
            })?;
            if let Some(raw) = safe_relative(&raw).ok() {
                paths.push(raw);
            }
            if paths.len() > entry_limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "压缩包文件数量超出限制",
                ));
            }
        }
        let root = common_root_prefix(&paths);
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("读取 zip 条目失败: {e}"),
                )
            })?;
            let raw = entry
                .enclosed_name()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "zip 条目路径不安全"))?;
            let rel = strip_root(&normalize_entry_path(&raw, false)?, root.as_deref());
            if rel.as_os_str().is_empty() || rel == Path::new(".") {
                continue;
            }
            let target = dest_dir.join(&rel);
            if let Some(mode) = entry.unix_mode() {
                if mode & 0o170000 == 0o120000 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("拒绝解压符号链接: {}", rel.display()),
                    ));
                }
            }
            if entry.is_dir() {
                fs::create_dir_all(&target)?;
                continue;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mode_opt = entry.unix_mode();
            let mut out = File::create(&target)?;
            io::copy(&mut (&mut entry).take(MAX_ENTRY_BYTES), &mut out)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Some(mode) = mode_opt {
                    let perms = mode & 0o777;
                    if perms != 0 {
                        let _ =
                            fs::set_permissions(&target, fs::Permissions::from_mode(perms | 0o400));
                    }
                }
            }
        }
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let file = File::open(archive_path)?;
        let gz = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(gz);
        let entries = archive.entries()?;
        let mut raw_paths = Vec::new();
        for entry in entries {
            let entry = entry?;
            if let Ok(path) = entry.path() {
                if let Ok(rel) = normalize_entry_path(&path, true) {
                    raw_paths.push(rel);
                }
            }
            if raw_paths.len() > entry_limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "压缩包文件数量超出限制",
                ));
            }
        }
        let root = common_root_prefix(&raw_paths);
        let gz = flate2::read::GzDecoder::new(File::open(archive_path)?);
        let mut archive = tar::Archive::new(gz);
        for entry in archive.entries()? {
            let mut entry = entry?;
            let header = entry.header().clone();
            let entry_type = header.entry_type();
            if !entry_type.is_file() && !entry_type.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("拒绝解压特殊类型条目: {entry_type:?}"),
                ));
            }
            let raw = entry.path()?.into_owned();
            let rel = strip_root(&normalize_entry_path(&raw, true)?, root.as_deref());
            if rel.as_os_str().is_empty() || rel == Path::new(".") {
                continue;
            }
            let target = dest_dir.join(&rel);
            if !target.starts_with(dest_dir) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "压缩包路径逃逸"));
            }
            if entry_type.is_dir() {
                fs::create_dir_all(&target)?;
                continue;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            let mut limited = (&mut entry).take(MAX_ENTRY_BYTES);
            let copied = io::copy(&mut limited, &mut out)?;
            if copied == MAX_ENTRY_BYTES && {
                let mut probe = [0u8; 1];
                limited.read(&mut probe).unwrap_or(0) > 0
            } {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "单个文件解压超出大小限制",
                ));
            }
            let mode = header.mode().unwrap_or(0o644) & 0o777;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perms = if mode != 0 { mode | 0o400 } else { 0o644 };
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(perms));
            }
        }
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "不支持的压缩包格式（仅支持 .tar.gz / .zip）: {}",
                archive_path.display()
            ),
        ));
    }

    if !dest_dir.join("index.mjs").is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SnowLuma 压缩包中未找到 index.mjs（包结构异常）",
        ));
    }
    Ok(vec![dest_dir.to_path_buf()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_and_extracts_tar_gz() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_tar = tmp.path().join("bad.tar.gz");
        {
            let f = File::create(&bad_tar).unwrap();
            use std::io::Write as _;
            let mut gz = flate2::write::GzEncoder::new(f, flate2::Compression::default());
            let mut header = [0u8; 512];
            let name = b"../evil.txt";
            header[..name.len()].copy_from_slice(name);
            let mode = format!("{:07o}\0", 0o644);
            header[100..108].copy_from_slice(mode.as_bytes());
            let size = format!("{:011o}\0", 5);
            header[124..136].copy_from_slice(size.as_bytes());
            header[156] = b'0';
            for b in &mut header[148..156] {
                *b = b' ';
            }
            let sum: u32 = header.iter().map(|b| *b as u32).sum();
            let chksum = format!("{:06o}\0 ", sum);
            header[148..156].copy_from_slice(chksum.as_bytes());
            gz.write_all(&header).unwrap();
            gz.write_all(b"hello").unwrap();
            gz.write_all(&[0u8; 507]).unwrap();
            gz.write_all(&[0u8; 1024]).unwrap();
            gz.finish().unwrap();
        }
        let dest = tmp.path().join("bad-dest");
        assert!(extract_archive(&bad_tar, &dest, 100).is_err());
        assert!(!tmp.path().join("evil.txt").exists());

        let ok_tar = tmp.path().join("ok.tar.gz");
        {
            let f = File::create(&ok_tar).unwrap();
            let gz = flate2::write::GzEncoder::new(f, flate2::Compression::default());
            let mut builder = tar::Builder::new(gz);
            let content = b"console.log('ok');\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "SnowLuma-v1/index.mjs", &content[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let ok_dest = tmp.path().join("ok-dest");
        extract_archive(&ok_tar, &ok_dest, 100).unwrap();
        assert!(ok_dest.join("index.mjs").is_file());
    }
}
