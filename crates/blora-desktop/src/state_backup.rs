// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! SQLite recovery points used by an activation that includes a data migration.
//! Snapshots are taken only after the daemon has released its home lock.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum BackupError {
    AlreadyExists,
    MissingDatabase,
    NotDirectory,
    Io(std::io::Error),
}

impl std::fmt::Display for BackupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for BackupError {}

impl From<std::io::Error> for BackupError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn create(home: &Path, recovery: &Path) -> Result<PathBuf, BackupError> {
    if recovery.exists() {
        return Err(BackupError::AlreadyExists);
    }
    let source = home.join("state.sqlite");
    ensure_regular_file(&source)?;
    if !source.is_file() {
        return Err(BackupError::MissingDatabase);
    }
    fs::create_dir_all(recovery.parent().unwrap_or(home))?;
    let temporary = recovery.with_extension(format!("{}.tmp", std::process::id()));
    if temporary.exists() {
        fs::remove_file(&temporary)?;
    }
    copy_private(&source, &temporary)?;
    for suffix in ["-wal", "-shm"] {
        let source_extra = PathBuf::from(format!("{}{suffix}", source.display()));
        ensure_optional_regular_file(&source_extra)?;
        let temporary_extra = PathBuf::from(format!("{}{suffix}", temporary.display()));
        if source_extra.is_file() {
            copy_private(&source_extra, &temporary_extra)?;
        } else if temporary_extra.exists() {
            fs::remove_file(temporary_extra)?;
        }
    }
    let snapshot = recovery.to_path_buf();
    if snapshot.exists() {
        return Err(BackupError::AlreadyExists);
    }
    fs::rename(&temporary, &snapshot)?;
    for suffix in ["-wal", "-shm"] {
        let temporary_extra = PathBuf::from(format!("{}{suffix}", temporary.display()));
        let snapshot_extra = PathBuf::from(format!("{}{suffix}", snapshot.display()));
        if temporary_extra.exists() {
            if snapshot_extra.exists() {
                fs::remove_file(&snapshot_extra)?;
            }
            fs::rename(temporary_extra, snapshot_extra)?;
        }
    }
    Ok(snapshot)
}

pub fn restore(home: &Path, snapshot: &Path) -> Result<(), BackupError> {
    ensure_regular_file(snapshot)?;
    if !snapshot.is_file() {
        return Err(BackupError::MissingDatabase);
    }
    let destination = home.join("state.sqlite");
    ensure_regular_or_absent(&destination)?;
    let temporary = home.join(format!(".state.sqlite.{}.tmp", std::process::id()));
    copy_private(snapshot, &temporary)?;
    fs::rename(&temporary, &destination)?;
    for suffix in ["-wal", "-shm"] {
        let source_extra = PathBuf::from(format!("{}{suffix}", snapshot.display()));
        ensure_optional_regular_file(&source_extra)?;
        let destination_extra = PathBuf::from(format!("{}{suffix}", destination.display()));
        ensure_regular_or_absent(&destination_extra)?;
        if source_extra.is_file() {
            copy_private(&source_extra, &destination_extra)?;
        } else if destination_extra.exists() {
            fs::remove_file(destination_extra)?;
        }
    }
    Ok(())
}

fn ensure_regular_or_absent(path: &Path) -> Result<(), BackupError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(BackupError::NotDirectory)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(BackupError::Io(error)),
    }
}

fn ensure_regular_file(path: &Path) -> Result<(), BackupError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => Ok(()),
        Ok(_) => Err(BackupError::NotDirectory),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(BackupError::Io(error)),
    }
}

fn ensure_optional_regular_file(path: &Path) -> Result<(), BackupError> {
    ensure_regular_or_absent(path)
}

fn copy_private(source: &Path, destination: &Path) -> Result<(), BackupError> {
    fs::copy(source, destination)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(destination, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_replaces_sidecars_instead_of_retaining_newer_ones() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("state.sqlite"), b"old").unwrap();
        let snapshot = create(&home, &root.path().join("recovery/state.sqlite")).unwrap();
        fs::write(home.join("state.sqlite"), b"new").unwrap();
        fs::write(home.join("state.sqlite-wal"), b"new wal").unwrap();
        restore(&home, &snapshot).unwrap();
        assert_eq!(fs::read(home.join("state.sqlite")).unwrap(), b"old");
        assert!(!home.join("state.sqlite-wal").exists());
    }
}
