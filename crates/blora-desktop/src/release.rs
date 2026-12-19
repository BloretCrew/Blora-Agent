// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Offline validation of a complete, signed release payload before its files
//! are activated. The activation itself stays in the platform installer.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use serde::Deserialize;

const MAX_MANIFEST_BYTES: u64 = 1 << 20;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum ReleaseError {
    ManifestTooLarge,
    InvalidManifest,
    InvalidVersion,
    InvalidDigest,
    InvalidFilePassport,
    TargetMismatch,
    DuplicateFile,
    MissingFile,
    MissingRequiredComponent,
    DigestMismatch,
    FileTooLarge,
    Symlink,
    ExtraFile,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    pub target_os: String,
    pub target_arch: String,
    pub files: Vec<ReleaseFile>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Clone)]
pub struct ReleaseFile {
    pub path: String,
    pub sha256: String,
}

/// Validates the payload as one unit. A bundle that omitted the shell, daemon,
/// bootstrapper, service definitions, or web assets cannot be activated.
pub fn verify_release(root: &Path, manifest: &ReleaseManifest) -> Result<(), ReleaseError> {
    if !valid_version(&manifest.version) {
        return Err(ReleaseError::InvalidVersion);
    }
    if manifest.target_os != std::env::consts::OS || manifest.target_arch != std::env::consts::ARCH
    {
        return Err(ReleaseError::TargetMismatch);
    }
    let root_metadata = std::fs::symlink_metadata(root).map_err(|_| ReleaseError::MissingFile)?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err(ReleaseError::Symlink);
    }
    let mut seen = BTreeSet::new();
    for file in &manifest.files {
        if !safe_relative(&file.path) {
            return Err(ReleaseError::InvalidFilePassport);
        }
        if !valid_sha256(&file.sha256) {
            return Err(ReleaseError::InvalidDigest);
        }
        if !seen.insert(file.path.as_str()) {
            return Err(ReleaseError::DuplicateFile);
        }
        let path = root.join(&file.path);
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => ReleaseError::MissingFile,
            _ => ReleaseError::InvalidFilePassport,
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(ReleaseError::Symlink);
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err(ReleaseError::FileTooLarge);
        }
        let bytes = std::fs::read(&path).map_err(|_| ReleaseError::MissingFile)?;
        if hex_digest(sha256(&bytes)) != file.sha256 {
            return Err(ReleaseError::DigestMismatch);
        }
    }
    for file in walk(root)? {
        let relative = file
            .strip_prefix(root)
            .map_err(|_| ReleaseError::InvalidFilePassport)?
            .to_string_lossy()
            .replace('\\', "/");
        if !seen.contains(relative.as_str()) {
            return Err(ReleaseError::ExtraFile);
        }
    }
    for required in required_components() {
        if !seen.contains(required) {
            return Err(ReleaseError::MissingRequiredComponent);
        }
    }
    Ok(())
}

fn required_components() -> [&'static str; 2] {
    if cfg!(windows) {
        ["bin/blora.exe", "bin/blora-desktop.exe"]
    } else {
        ["bin/blora", "bin/blora-desktop"]
    }
}

/// The manifest is replaced by the activation record after installation, so
/// the staged tree alone is complete. `root` is accepted so callers cannot
/// accidentally validate a manifest outside the installation root.
pub fn read_manifest(root: &Path, path: &Path) -> Result<ReleaseManifest, ReleaseError> {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(ReleaseError::InvalidManifest);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(ReleaseError::InvalidManifest),
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| ReleaseError::InvalidManifest)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(ReleaseError::InvalidManifest);
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(ReleaseError::ManifestTooLarge);
    }
    serde_json::from_slice(&std::fs::read(path).map_err(|_| ReleaseError::InvalidManifest)?)
        .map_err(|_| ReleaseError::InvalidManifest)
}

fn walk(root: &Path) -> Result<Vec<std::path::PathBuf>, ReleaseError> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).map_err(|_| ReleaseError::InvalidFilePassport)? {
            let entry = entry.map_err(|_| ReleaseError::InvalidFilePassport)?;
            if entry.file_name() == "blora-release.json" {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|_| ReleaseError::InvalidFilePassport)?;
            if kind.is_symlink() || (!kind.is_dir() && !kind.is_file()) {
                return Err(ReleaseError::Symlink);
            }
            if kind.is_dir() {
                pending.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    Ok(files)
}

fn safe_relative(path: &str) -> bool {
    let path = Path::new(path);
    !path.is_absolute()
        && !path.to_string_lossy().contains('\\')
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !path.as_os_str().is_empty()
        && path
            .to_string_lossy()
            .split('/')
            .all(|part| !part.is_empty())
}

pub(crate) fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version.split('/').count() == 1
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".+-_".contains(&byte))
}

fn valid_sha256(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hash = sha2::Sha256::new();
    use sha2::Digest;
    hash.update(bytes);
    hash.finalize().into()
}

fn hex_digest(bytes: [u8; 32]) -> String {
    use std::fmt::Write;
    bytes
        .into_iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            write!(&mut text, "{byte:02x}").expect("a String is writable");
            text
        })
}

#[cfg(test)]
pub(crate) fn digest_for_test(bytes: &[u8]) -> String {
    hex_digest(sha256(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(files: &[(String, &[u8])]) -> ReleaseManifest {
        ReleaseManifest {
            version: "v1".into(),
            target_os: std::env::consts::OS.into(),
            target_arch: std::env::consts::ARCH.into(),
            files: files
                .iter()
                .map(|(path, bytes)| ReleaseFile {
                    path: path.clone(),
                    sha256: digest_for_test(bytes),
                })
                .collect(),
        }
    }

    fn write_release(root: &Path, files: &[(String, &[u8])]) {
        for (path, bytes) in files {
            let target = root.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(target, bytes).unwrap();
        }
    }

    fn binary(name: &str) -> String {
        if cfg!(windows) {
            format!("bin/{name}.exe")
        } else {
            format!("bin/{name}")
        }
    }

    fn required() -> [(String, &'static [u8]); 2] {
        [
            (binary("blora"), b"daemon"),
            (binary("blora-desktop"), b"shell"),
        ]
    }

    #[test]
    fn digest_has_a_stable_hex_form() {
        assert_eq!(
            hex_digest(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn rejects_traversal_and_non_sha256_digests_before_reading_files() {
        for path in ["../blora", "/usr/bin/blora", "web/../blora", "web//x"] {
            assert!(!safe_relative(path), "{path}");
        }
        assert!(!valid_sha256("abc"));
        assert!(!valid_version("../latest"));
    }

    #[test]
    fn accepts_a_complete_matching_release() {
        let dir = tempfile::tempdir().unwrap();
        let files = required();
        write_release(dir.path(), &files);
        verify_release(dir.path(), &manifest(&files)).unwrap();
    }

    #[test]
    fn rejects_missing_components_and_extra_files() {
        let dir = tempfile::tempdir().unwrap();
        let files = required();
        write_release(dir.path(), &files);
        assert_eq!(
            verify_release(dir.path(), &manifest(&files[..1])).unwrap_err(),
            ReleaseError::ExtraFile
        );
        std::fs::remove_file(dir.path().join(&files[1].0)).unwrap();
        assert_eq!(
            verify_release(dir.path(), &manifest(&files[..1])).unwrap_err(),
            ReleaseError::MissingRequiredComponent
        );
        write_release(dir.path(), &files);
        std::fs::write(dir.path().join("bin/extra"), b"extra").unwrap();
        assert_eq!(
            verify_release(dir.path(), &manifest(&files)).unwrap_err(),
            ReleaseError::ExtraFile
        );
    }

    #[test]
    fn rejects_duplicate_digest_mismatch_and_wrong_target() {
        let dir = tempfile::tempdir().unwrap();
        let files = required();
        write_release(dir.path(), &files);
        let mut duplicate = manifest(&files);
        duplicate.files.push(duplicate.files[0].clone());
        assert_eq!(
            verify_release(dir.path(), &duplicate).unwrap_err(),
            ReleaseError::DuplicateFile
        );
        let mut wrong = manifest(&files);
        wrong.files[0].sha256 = "0".repeat(64);
        assert_eq!(
            verify_release(dir.path(), &wrong).unwrap_err(),
            ReleaseError::DigestMismatch
        );
        let mut target = manifest(&files);
        target.target_arch = "not-the-current-arch".into();
        assert_eq!(
            verify_release(dir.path(), &target).unwrap_err(),
            ReleaseError::TargetMismatch
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let files = required();
        write_release(dir.path(), &files);
        std::fs::remove_file(dir.path().join(&files[0].0)).unwrap();
        symlink(dir.path().join(&files[1].0), dir.path().join(&files[0].0)).unwrap();
        assert_eq!(
            verify_release(dir.path(), &manifest(&files)).unwrap_err(),
            ReleaseError::Symlink
        );
    }

    #[test]
    fn rejects_oversized_files_before_reading_them() {
        let dir = tempfile::tempdir().unwrap();
        let files = required();
        write_release(dir.path(), &files);
        let oversized = dir.path().join(&files[0].0);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&oversized)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert_eq!(
            verify_release(dir.path(), &manifest(&files)).unwrap_err(),
            ReleaseError::FileTooLarge
        );
    }
}
