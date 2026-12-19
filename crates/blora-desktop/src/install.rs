// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Immutable installations and their resumable activation transaction.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::release::{ReleaseError, read_manifest, verify_release};

#[derive(Debug)]
pub enum InstallError {
    InvalidRoot,
    Release(ReleaseError),
    NoActiveRelease,
    VersionMismatch,
    VersionConflict,
    InvalidState,
    ReleaseInUse,
    UnknownLauncher,
    ServiceBusy,
    ServiceUnavailable,
    VerificationFailed,
    AlreadyInstalled,
    Io(std::io::Error),
}

impl From<std::io::Error> for InstallError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ReleaseError> for InstallError {
    fn from(error: ReleaseError) -> Self {
        Self::Release(error)
    }
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for InstallError {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Activation {
    pub current: String,
    pub previous: Option<String>,
    #[serde(default)]
    pub updating: bool,
}

pub const MANIFEST: &str = "blora-release.json";
pub const ACTIVE: &str = "active.json";

/// Install a complete version into its own directory. The final rename is the
/// commit point, so an interrupted copy never becomes an available version.
pub fn stage(root: &Path, version: &str, source: &Path) -> Result<PathBuf, InstallError> {
    let releases = releases_dir(root)?;
    let manifest = read_manifest(root, &source.join(MANIFEST))?;
    if manifest.version != version {
        return Err(InstallError::VersionMismatch);
    }
    verify_release(source, &manifest)?;
    fs::create_dir_all(&releases)?;
    let target = releases.join(version);
    if target.exists() {
        return Err(InstallError::VersionConflict);
    }
    let temporary = releases.join(format!(".{version}.{}.tmp", std::process::id()));
    if temporary.exists() {
        fs::remove_dir_all(&temporary)?;
    }
    copy_tree(source, &temporary)?;
    fs::rename(&temporary, &target)?;
    Ok(target)
}

/// The caller performs service maintenance and backup around this operation.
/// The state file is the commit record; a failure here leaves the old target.
pub fn activate(root: &Path, version: &str) -> Result<Activation, InstallError> {
    let releases = releases_dir(root)?;
    if !releases.join(version).is_dir() {
        return Err(InstallError::NoActiveRelease);
    }
    let previous = current(root).ok();
    let activation = Activation {
        current: version.to_owned(),
        previous,
        updating: false,
    };
    write_activation(root, activation)
}

fn write_activation(root: &Path, activation: Activation) -> Result<Activation, InstallError> {
    let temporary = root.join(format!(".{ACTIVE}.{}.tmp", std::process::id()));
    fs::create_dir_all(root)?;
    let mut bytes = serde_json::to_vec(&activation).map_err(|_| InstallError::InvalidState)?;
    bytes.push(b'\n');
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, root.join(ACTIVE))?;
    Ok(activation)
}

pub fn activation(root: &Path) -> Result<Activation, InstallError> {
    let bytes = fs::read(root.join(ACTIVE))?;
    let state: Activation =
        serde_json::from_slice(&bytes).map_err(|_| InstallError::InvalidState)?;
    if !releases_dir(root)?.join(&state.current).is_dir() {
        return Err(InstallError::InvalidState);
    }
    Ok(state)
}

pub fn begin_activation(root: &Path, version: &str) -> Result<Activation, InstallError> {
    let previous = current(root).ok();
    if !releases_dir(root)?.join(version).is_dir() {
        return Err(InstallError::NoActiveRelease);
    }
    write_activation(
        root,
        Activation {
            current: version.to_owned(),
            previous,
            updating: true,
        },
    )
}

pub fn finish_activation(root: &Path) -> Result<Activation, InstallError> {
    let mut state = activation(root)?;
    if !state.updating {
        return Err(InstallError::InvalidState);
    }
    state.updating = false;
    write_activation(root, state)
}

pub fn current(root: &Path) -> Result<String, InstallError> {
    let state = activation(root)?;
    Ok(state.current)
}

pub fn release_dir(root: &Path, version: &str) -> Result<PathBuf, InstallError> {
    let path = releases_dir(root)?.join(version);
    if !path.is_dir() {
        return Err(InstallError::NoActiveRelease);
    }
    Ok(path)
}

/// Install the stable launcher and `.cmd` shim that `PATH` refers to. It only
/// points at the immutable activation record, so updating never rewrites a
/// running executable. Foreign launchers are rejected instead of overwritten.
pub fn install_launcher(
    root: &Path,
    bin_dir: &Path,
    name: &str,
    windows: bool,
) -> Result<PathBuf, InstallError> {
    fs::create_dir_all(bin_dir)?;
    let temporary = bin_dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let target = if windows {
        bin_dir.join(format!("{name}.cmd"))
    } else {
        bin_dir.join(name)
    };
    if target.exists() {
        ensure_owned_launcher(&target)?;
    }
    let bytes = if windows {
        render_windows_launcher(root)
    } else {
        render_unix_launcher(root)
    };
    fs::write(&temporary, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755))?;
    }
    fs::rename(&temporary, &target)?;
    Ok(target)
}

pub fn launcher_target(root: &Path) -> PathBuf {
    root.join("current")
}

pub fn activate_launcher(root: &Path) -> Result<Option<String>, InstallError> {
    let state = activation(root)?;
    let releases = releases_dir(root)?;
    let target = launcher_target(root);
    let temporary = root.join(format!("current.{}.tmp", std::process::id()));
    if temporary.exists() {
        remove_link_or_dir(&temporary)?;
    }
    #[cfg(unix)]
    {
        let destination = releases.join(&state.current);
        std::os::unix::fs::symlink(&destination, &temporary)?;
        replace_link(&temporary, &target)?;
    }
    #[cfg(windows)]
    {
        // Windows has no portable symlink without Developer Mode. The stable
        // batch launcher reads this version marker and resolves the immutable
        // release directory explicitly.
        fs::write(&temporary, format!("{}\n", state.current))?;
        let backup = root.join(format!("current.{}.old", std::process::id()));
        if target.exists() {
            fs::rename(&target, &backup)?;
        }
        match fs::rename(&temporary, &target) {
            Ok(()) => {
                let _ = fs::remove_file(&backup);
            }
            Err(error) => {
                if backup.exists() {
                    fs::rename(&backup, &target)?;
                }
                return Err(error.into());
            }
        }
    }
    Ok(state.previous)
}

fn replace_link(temporary: &Path, target: &Path) -> Result<(), InstallError> {
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let backup = target.with_extension(format!("old.{}", std::process::id()));
            if backup.exists() {
                fs::remove_file(&backup)?;
            }
            fs::rename(target, &backup)?;
            match fs::rename(temporary, target) {
                Ok(()) => {
                    fs::remove_file(backup)?;
                    Ok(())
                }
                Err(error) => {
                    fs::rename(&backup, target)?;
                    Err(error.into())
                }
            }
        }
        Ok(_) => Err(InstallError::UnknownLauncher),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::rename(temporary, target)?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn remove_link_or_dir(path: &Path) -> Result<(), InstallError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn remove_installed_tree(root: &Path, preserve_home: bool) -> Result<(), InstallError> {
    let Some(meta) = fs::symlink_metadata(root).ok() else {
        return Ok(());
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(InstallError::InvalidRoot);
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if preserve_home && entry.file_name() == "home" {
            continue;
        }
        if path.is_dir() && !entry.file_type()?.is_symlink() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn ensure_owned_launcher(path: &Path) -> Result<(), InstallError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(InstallError::UnknownLauncher);
    }
    let bytes = fs::read(path)?;
    if bytes
        .windows(b"blora launcher v1".len())
        .any(|window| window == b"blora launcher v1")
    {
        Ok(())
    } else {
        Err(InstallError::UnknownLauncher)
    }
}

fn render_unix_launcher(root: &Path) -> Vec<u8> {
    let quoted = shell_single_quote(&root.display().to_string());
    format!(
        "#!/bin/sh\n# blora launcher v1\n# Resolves the active immutable Blora release.\nset -eu\nBLORA_INSTALL_ROOT={quoted}\nexport BLORA_INSTALL_ROOT\nexec \"$BLORA_INSTALL_ROOT/current/bin/blora\" \"$@\"\n"
    )
    .into_bytes()
}

fn render_windows_launcher(root: &Path) -> Vec<u8> {
    let escaped_root = root.display().to_string().replace('"', "\"");
    format!(
        "@echo off\r\nrem blora launcher v1\r\nset \"BLORA_INSTALL_ROOT={escaped_root}\"\r\nset /p BLORA_VERSION=<\"%BLORA_INSTALL_ROOT%\\current\"\r\nif not defined BLORA_VERSION exit /b 1\r\n\"%BLORA_INSTALL_ROOT%\\releases\\%BLORA_VERSION%\\bin\\blora.exe\" %*\r\n",
    )
    .into_bytes()
}

/// Remove only the launcher files owned by this installer. A foreign `blora`
/// command is never deleted or overwritten.
pub fn remove_launcher(bin_dir: &Path, name: &str, windows: bool) -> Result<(), InstallError> {
    let names: &[String] = if windows {
        &[format!("{name}.cmd")]
    } else {
        &[name.to_owned()]
    };
    for file_name in names {
        let path = bin_dir.join(file_name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(InstallError::UnknownLauncher);
        }
        ensure_owned_launcher(&path)?;
        fs::remove_file(path)?;
    }
    Ok(())
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn rollback(root: &Path) -> Result<String, InstallError> {
    let state = activation(root)?;
    let previous = state.previous.ok_or(InstallError::NoActiveRelease)?;
    activate(root, &previous)?;
    Ok(previous)
}

pub fn remove_staged(root: &Path, version: &str) -> Result<(), InstallError> {
    let releases = releases_dir(root)?;
    let target = releases.join(version);
    if target.exists() && current(root).ok().as_deref() != Some(version) {
        fs::remove_dir_all(target)?;
    }
    Ok(())
}

#[cfg(test)]
mod launcher_tests {
    use super::*;

    fn binary(name: &str) -> String {
        if cfg!(windows) {
            format!("bin/{name}.exe")
        } else {
            format!("bin/{name}")
        }
    }

    fn stage_release(root: &Path, version: &str) {
        let source = root.join(format!("source-{version}"));
        let daemon = binary("blora");
        let desktop = binary("blora-desktop");
        fs::create_dir_all(source.join("bin")).unwrap();
        fs::write(source.join(&daemon), b"blora").unwrap();
        fs::write(source.join(&desktop), b"desktop").unwrap();
        let manifest = serde_json::json!({
            "version": version,
            "target_os": std::env::consts::OS,
            "target_arch": std::env::consts::ARCH,
            "files": [
                {"path": daemon, "sha256": crate::release::digest_for_test(b"blora")},
                {"path": desktop, "sha256": crate::release::digest_for_test(b"desktop")}
            ]
        });
        fs::write(
            source.join(MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        stage(root, version, &source).unwrap();
        fs::remove_dir_all(source).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn activation_updates_and_rolls_back_the_unix_launcher() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().join("install");
        let bin = workspace.path().join("bin");
        stage_release(&root, "v1");
        stage_release(&root, "v2");
        activate(&root, "v1").unwrap();
        activate_launcher(&root).unwrap();
        install_launcher(&root, &bin, "blora", false).unwrap();
        activate(&root, "v2").unwrap();
        activate_launcher(&root).unwrap();
        assert_eq!(current(&root).unwrap(), "v2");
        activate(&root, "v1").unwrap();
        activate_launcher(&root).unwrap();
        assert_eq!(current(&root).unwrap(), "v1");
        assert_eq!(
            launcher_target(&root).canonicalize().unwrap(),
            root.join("releases/v1").canonicalize().unwrap()
        );
        assert!(bin.join("blora").is_file());
    }

    #[test]
    fn install_launcher_rejects_an_unmanaged_command() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().join("install");
        let bin = workspace.path().join("bin");
        let windows = cfg!(windows);
        let name = if windows { "blora.cmd" } else { "blora" };
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join(name), b"#!/bin/sh\necho foreign\n").unwrap();
        assert!(matches!(
            install_launcher(&root, &bin, "blora", windows),
            Err(InstallError::UnknownLauncher)
        ));
        assert_eq!(
            fs::read(bin.join(name)).unwrap(),
            b"#!/bin/sh\necho foreign\n"
        );
    }

    #[test]
    fn windows_launcher_resolves_the_active_release_through_the_marker() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let rendered = String::from_utf8(render_windows_launcher(root)).unwrap();
        assert!(rendered.contains("releases\\%BLORA_VERSION%\\bin\\blora.exe"));
        assert!(rendered.contains("blora launcher v1"));
    }
}

/// Recover from an activation interrupted before the new service was fully
/// verified. This function only touches the release directory; the helper
/// restores the matching SQLite snapshot while the service is stopped.
pub fn recover_interrupted(root: &Path) -> Result<Option<String>, InstallError> {
    let state = match activation(root) {
        Ok(state) => state,
        Err(InstallError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !state.updating {
        return Ok(Some(state.current));
    }
    rollback(root).map(Some)
}

fn releases_dir(root: &Path) -> Result<PathBuf, InstallError> {
    if root.as_os_str().is_empty() {
        return Err(InstallError::InvalidRoot);
    }
    Ok(root.join("releases"))
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), InstallError> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_name() == MANIFEST {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() || (!kind.is_file() && !kind.is_dir()) {
            return Err(InstallError::Release(ReleaseError::Symlink));
        }
        let destination = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_state_changes_only_after_the_copy_is_committed() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let release = root.join("releases/v1");
        fs::create_dir_all(&release).unwrap();
        assert!(current(root).is_err());
        activate(root, "v1").unwrap();
        assert_eq!(current(root).unwrap(), "v1");
        assert!(activate(root, "missing").is_err());
        assert_eq!(current(root).unwrap(), "v1");
    }
}
