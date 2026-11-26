// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::fs::{File, OpenOptions};
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Discovery {
    pid: u32,
    endpoint: String,
    protocol_version: u32,
}

struct DaemonFileLock(Option<File>);

impl Drop for DaemonFileLock {
    fn drop(&mut self) {
        if let Some(file) = self.0.as_ref() {
            use fs4::FileExt;
            let _ = FileExt::unlock(file);
        }
    }
}

struct DiscoveryPublishGuard {
    paths: Vec<PathBuf>,
    committed: bool,
}

impl DiscoveryPublishGuard {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for DiscoveryPublishGuard {
    fn drop(&mut self) {
        if !self.committed {
            for path in &self.paths {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[derive(Debug)]
pub struct DaemonLock {
    _file: File,
    discovery_path: PathBuf,
    control_path: PathBuf,
    control_token: String,
}

impl DaemonLock {
    pub fn acquire(home: &Path, endpoint: SocketAddr) -> io::Result<Self> {
        std::fs::create_dir_all(home)?;
        restrict_permissions(home)?;
        let lock_path = home.join("daemon.lock");
        match std::fs::symlink_metadata(&lock_path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "daemon lock must be a regular non-symlink file",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)?;
        restrict_permissions(&lock_path)?;
        use fs4::FileExt;
        FileExt::try_lock(&file).map_err(|error| match error {
            fs4::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::AlreadyExists,
                "daemon already holds the home lock",
            ),
            fs4::TryLockError::Error(error) => error,
        })?;
        let mut lock_guard = DaemonFileLock(Some(file));

        let control_token = uuid::Uuid::new_v4().to_string();
        let control_path = home.join("daemon.control");
        let discovery_path = home.join("daemon.json");
        let publish_id = uuid::Uuid::new_v4();
        let control_temp = home.join(format!("daemon.control.{publish_id}.tmp"));
        let temp_path = home.join(format!("daemon.{publish_id}.tmp"));
        let mut publish_guard = DiscoveryPublishGuard::new(vec![
            control_path.clone(),
            discovery_path.clone(),
            control_temp.clone(),
            temp_path.clone(),
        ]);
        write_private_file(&control_temp, control_token.as_bytes())?;
        std::fs::rename(&control_temp, &control_path)?;
        let _ = std::fs::remove_file(&discovery_path);
        let record = Discovery {
            pid: std::process::id(),
            endpoint: endpoint.to_string(),
            protocol_version: PROTOCOL_VERSION,
        };
        let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        {
            let mut temp = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temp_path)?;
            restrict_permissions(&temp_path)?;
            use std::io::Write;
            temp.write_all(&bytes)?;
            temp.sync_all()?;
        }
        std::fs::rename(&temp_path, &discovery_path)?;
        publish_guard.commit();
        let file = lock_guard.0.take().expect("daemon lock guard owns file");
        Ok(Self {
            _file: file,
            discovery_path,
            control_path,
            control_token,
        })
    }
}

impl DaemonLock {
    pub fn control_token(&self) -> &str {
        &self.control_token
    }
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        use fs4::FileExt;
        let _ = FileExt::unlock(&self._file);
        let _ = std::fs::remove_file(&self.discovery_path);
        let _ = std::fs::remove_file(&self.control_path);
    }
}

pub struct HomeLockGuard {
    _file: File,
}

pub fn acquire_exclusive_home(home: &Path) -> io::Result<HomeLockGuard> {
    std::fs::create_dir_all(home)?;
    restrict_permissions(home)?;
    let path = home.join("daemon.lock");
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "daemon lock must be a regular non-symlink file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    restrict_permissions(&home.join("daemon.lock"))?;
    use fs4::FileExt;
    FileExt::try_lock(&file).map_err(|error| match error {
        fs4::TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            "a daemon or Runtime owns this BLORA_HOME",
        ),
        fs4::TryLockError::Error(error) => error,
    })?;
    Ok(HomeLockGuard { _file: file })
}

pub fn ensure_home_unlocked(home: &Path) -> io::Result<()> {
    let lock_path = home.join("daemon.lock");
    let metadata = match std::fs::symlink_metadata(&lock_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "daemon lock must be a regular non-symlink file",
        ));
    }
    let file = OpenOptions::new().read(true).write(true).open(lock_path)?;
    use fs4::FileExt;
    match FileExt::try_lock(&file) {
        Ok(()) => Ok(()),
        Err(fs4::TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "the daemon owns this BLORA_HOME; use `blora daemon attach` or `blora daemon stop`",
        )),
        Err(fs4::TryLockError::Error(error)) => Err(error),
    }
}

pub fn read_control_token(home: &Path) -> io::Result<String> {
    let path = home.join("daemon.control");
    let link_metadata = std::fs::symlink_metadata(&path)?;
    if link_metadata.file_type().is_symlink() || !link_metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "daemon control token must be a regular non-symlink file",
        ));
    }
    let metadata = link_metadata;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "daemon control token permissions are too broad",
            ));
        }
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        blora_types::restrict_private_path(home, true)?;
        blora_types::restrict_private_path(&path, false)?;
    }
    #[cfg(not(windows))]
    std::fs::read_to_string(path)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    use std::io::Write;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    restrict_permissions(path)
}

pub fn read_discovery(home: &Path) -> io::Result<Option<(SocketAddr, u32)>> {
    let path = home.join("daemon.json");
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "daemon discovery must be a regular non-symlink file",
        ));
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let record: Discovery = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if record.protocol_version != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "daemon protocol version {} is unsupported",
                record.protocol_version
            ),
        ));
    }
    let endpoint: SocketAddr = record.endpoint.parse().map_err(io::Error::other)?;
    if !endpoint.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "daemon discovery endpoint is not loopback",
        ));
    }
    if TcpStream::connect_timeout(&endpoint, Duration::from_millis(250)).is_err() {
        return Ok(None);
    }
    Ok(Some((endpoint, record.pid)))
}

fn restrict_permissions(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private path must not be a symlink",
        ));
    }
    blora_types::restrict_private_path(path, metadata.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    #[test]
    fn private_path_modes_are_restricted_by_kind() {
        let dir = tempfile::tempdir().unwrap();
        let private_dir = dir.path().join("private");
        std::fs::create_dir(&private_dir).unwrap();
        restrict_permissions(&private_dir).unwrap();
        let private_file = private_dir.join("token");
        write_private_file(&private_file, b"secret").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&private_dir)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&private_file)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn discovery_rejects_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.json");
        std::fs::write(
            &target,
            br#"{"pid":1,"endpoint":"127.0.0.1:8787","protocol_version":1}"#,
        )
        .unwrap();
        symlink(&target, dir.path().join("daemon.json")).unwrap();
        assert_eq!(
            read_discovery(dir.path()).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[cfg(unix)]
    #[test]
    fn failed_discovery_publish_removes_control_token_and_releases_lock() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("daemon.json")).unwrap();
        let endpoint = "127.0.0.1:8787".parse().unwrap();
        assert!(DaemonLock::acquire(dir.path(), endpoint).is_err());
        assert!(dir.path().join("daemon.json").is_dir());
        assert!(!dir.path().join("daemon.control").exists());
        assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
        assert!(acquire_exclusive_home(dir.path()).is_ok());
    }

    #[test]
    fn discovery_treats_unreachable_endpoint_as_stale() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint: SocketAddr = "127.0.0.1:0".parse().unwrap();
        std::fs::write(
            dir.path().join("daemon.json"),
            serde_json::to_vec(&Discovery {
                pid: 123,
                endpoint: endpoint.to_string(),
                protocol_version: PROTOCOL_VERSION,
            })
            .unwrap(),
        )
        .unwrap();
        assert!(read_discovery(dir.path()).unwrap().is_none());
        assert!(dir.path().join("daemon.json").exists());
    }

    #[test]
    fn discovery_rejects_non_loopback_and_wrong_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.json");
        std::fs::write(
            &path,
            br#"{"pid":1,"endpoint":"192.0.2.1:8787","protocol_version":1}"#,
        )
        .unwrap();
        assert_eq!(
            read_discovery(dir.path()).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        std::fs::write(
            &path,
            br#"{"pid":1,"endpoint":"127.0.0.1:8787","protocol_version":99}"#,
        )
        .unwrap();
        assert_eq!(
            read_discovery(dir.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[cfg(windows)]
    #[test]
    fn daemon_home_and_control_token_have_protected_current_user_only_acl() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("daemon-home");
        std::fs::create_dir(&home).unwrap();
        restrict_permissions(&home).unwrap();
        let token = home.join("daemon.control");
        write_private_file(&token, b"private-token").unwrap();
        restrict_permissions(&token).unwrap();
        assert_eq!(read_control_token(&home).unwrap(), "private-token");

        let script = r#"$ErrorActionPreference = 'Stop'
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
foreach ($path in @($env:BLORA_TEST_HOME, $env:BLORA_TEST_TOKEN)) {
    $acl = Get-Acl -LiteralPath $path
    if (-not $acl.AreAccessRulesProtected) { exit 2 }
    $sids = @($acl.Access | ForEach-Object { $_.IdentityReference.Translate([System.Security.Principal.SecurityIdentifier]).Value } | Sort-Object -Unique)
    if ($sids.Count -ne 1 -or $sids[0] -ne $identity) { exit 3 }
}
"#;
        let result = std::process::Command::new("powershell.exe")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .env("BLORA_TEST_HOME", &home)
            .env("BLORA_TEST_TOKEN", &token)
            .status()
            .unwrap();
        assert!(
            result.success(),
            "home or token ACL is not current-user-only"
        );
    }

    #[cfg(unix)]
    #[test]
    fn daemon_lock_rejects_symlinked_lock_file() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "do not lock this file").unwrap();
        symlink(&target, dir.path().join("daemon.lock")).unwrap();
        let address = "127.0.0.1:8787".parse().unwrap();
        assert_eq!(
            DaemonLock::acquire(dir.path(), address).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            std::fs::read_to_string(target).unwrap(),
            "do not lock this file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn regular_cli_runtime_is_refused_while_daemon_holds_home_lock() {
        let dir = tempfile::tempdir().unwrap();
        let address = "127.0.0.1:8787".parse().unwrap();
        let lock = DaemonLock::acquire(dir.path(), address).unwrap();
        let open_runtime_store = || {
            blora_storage::SqliteStore::open_shared(
                dir.path().join("state.sqlite"),
                dir.path().join("daemon.lock"),
            )
        };
        match open_runtime_store() {
            Ok(_) => panic!("Runtime unexpectedly opened while daemon owns the home lock"),
            Err(error) => assert!(
                error.to_string().contains("operation would block"),
                "unexpected shared-lock error: {error}"
            ),
        }
        drop(lock);
        if let Err(error) = open_runtime_store() {
            panic!("Runtime could not acquire released daemon lock: {error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn daemon_lock_serializes_instances_and_cleans_private_files() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let first = DaemonLock::acquire(dir.path(), address).unwrap();
        assert_eq!(
            DaemonLock::acquire(dir.path(), address).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("daemon.control"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(read_discovery(dir.path()).unwrap().unwrap().0, address);
        drop(first);
        assert!(read_discovery(dir.path()).unwrap().is_none());
        assert!(!dir.path().join("daemon.control").exists());
    }
}
