// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Persisted daemon network exposure and access-token configuration.

use serde::{Deserialize, Serialize};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};

pub const NETWORK_CONFIG_FILE: &str = "daemon.network.json";
pub const ACCESS_TOKEN_FILE: &str = "daemon.access";
pub const DEFAULT_NETWORK_PORT: u16 = 8787;
pub const ACCESS_TOKEN_PREFIX: &str = "bld_";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonListenScope {
    #[default]
    Loopback,
    Lan,
}

impl DaemonListenScope {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loopback => "loopback",
            Self::Lan => "lan",
        }
    }

    #[must_use]
    pub fn is_lan(self) -> bool {
        matches!(self, Self::Lan)
    }
}

fn default_port() -> u16 {
    DEFAULT_NETWORK_PORT
}

fn default_true() -> bool {
    true
}

/// Daemon network settings persisted under `$BLORA_HOME/daemon.network.json`.
///
/// The daemon only binds non-loopback addresses when the settings explicitly
/// select LAN exposure with token authentication and a fixed port.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonNetworkConfig {
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub listen_scope: DaemonListenScope,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub auth_required: bool,
    #[serde(default = "default_true")]
    pub rate_limit: bool,
}

impl Default for DaemonNetworkConfig {
    fn default() -> Self {
        Self {
            version: 0,
            listen_scope: DaemonListenScope::Loopback,
            port: DEFAULT_NETWORK_PORT,
            auth_required: true,
            rate_limit: true,
        }
    }
}

impl DaemonNetworkConfig {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.listen_scope.is_lan() {
            if !self.auth_required {
                return Err("开放局域网访问时必须启用访问令牌鉴权".to_owned());
            }
            if self.port == 0 {
                return Err("开放局域网访问时必须指定固定监听端口".to_owned());
            }
        }
        if self.port != 0 && self.port < 1024 {
            return Err("监听端口需为 1024–65535（回环可用 0 自动分配）".to_owned());
        }
        Ok(())
    }

    /// Socket address used for listening according to these settings.
    #[must_use]
    pub fn bind_address(&self) -> SocketAddr {
        match self.listen_scope {
            DaemonListenScope::Loopback => {
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port)
            }
            DaemonListenScope::Lan => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), self.port),
        }
    }

    /// Browser URLs that reach this daemon from the local network.
    #[must_use]
    pub fn lan_urls(&self) -> Vec<String> {
        if !self.listen_scope.is_lan() {
            return Vec::new();
        }
        lan_urls(self.port)
    }
}

pub fn network_config_path(home: &Path) -> PathBuf {
    home.join(NETWORK_CONFIG_FILE)
}

pub fn access_token_path(home: &Path) -> PathBuf {
    home.join(ACCESS_TOKEN_FILE)
}

pub(crate) fn reject_symlink_or_nonfile(path: &Path, label: &str) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} must be a regular non-symlink file"),
            ))
        }
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn network_config_exists(home: &Path) -> io::Result<bool> {
    reject_symlink_or_nonfile(&network_config_path(home), "daemon network settings")
}

pub fn load_daemon_network_config(home: &Path) -> io::Result<DaemonNetworkConfig> {
    let path = network_config_path(home);
    if !reject_symlink_or_nonfile(&path, "daemon network settings")? {
        return Ok(DaemonNetworkConfig::default());
    }
    let bytes = std::fs::read(&path)?;
    let config: DaemonNetworkConfig = serde_json::from_slice(&bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid daemon network settings: {error}"),
        )
    })?;
    config
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(config)
}

pub fn save_daemon_network_config(home: &Path, config: &DaemonNetworkConfig) -> io::Result<()> {
    config
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    std::fs::create_dir_all(home)?;
    crate::restrict_private_path(home, true)?;
    let path = network_config_path(home);
    let _ = reject_symlink_or_nonfile(&path, "daemon network settings")?;
    let bytes = serde_json::to_vec_pretty(config).map_err(io::Error::other)?;
    write_private_atomic(home, &path, &bytes)
}

pub fn generate_daemon_access_token() -> String {
    format!("{ACCESS_TOKEN_PREFIX}{}", uuid::Uuid::new_v4().simple())
}

pub fn read_daemon_access_token(home: &Path) -> io::Result<Option<String>> {
    let path = access_token_path(home);
    if !reject_symlink_or_nonfile(&path, "daemon access token")? {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "daemon access token permissions are too broad",
            ));
        }
    }
    #[cfg(windows)]
    {
        crate::restrict_private_path(home, true)
            .and_then(|()| crate::restrict_private_path(&path, false))?;
    }
    let token = std::fs::read_to_string(&path)?;
    let token = token.trim();
    if token.is_empty() {
        return Ok(None);
    }
    Ok(Some(token.to_owned()))
}

pub fn write_daemon_access_token(home: &Path, token: &str) -> io::Result<()> {
    let token = token.trim();
    if token.is_empty()
        || token.len() > 256
        || token
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "daemon access token must be a single non-empty printable value",
        ));
    }
    std::fs::create_dir_all(home)?;
    crate::restrict_private_path(home, true)?;
    let path = access_token_path(home);
    let _ = reject_symlink_or_nonfile(&path, "daemon access token")?;
    write_private_atomic(home, &path, token.as_bytes())
}

pub fn ensure_daemon_access_token(home: &Path) -> io::Result<String> {
    if let Some(token) = read_daemon_access_token(home)? {
        return Ok(token);
    }
    let token = generate_daemon_access_token();
    write_daemon_access_token(home, &token)?;
    Ok(token)
}

/// Masked token display safest for logs and list rows.
#[must_use]
pub fn daemon_access_token_preview(token: &str) -> String {
    if token.len() <= 8 {
        return "…".to_owned();
    }
    let prefix = &token[..4];
    let suffix = &token[token.len() - 4..];
    format!("{prefix}…{suffix}")
}

pub(crate) fn write_private_atomic(home: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let temporary = home.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("daemon"),
        uuid::Uuid::new_v4().simple()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    crate::restrict_private_path(&temporary, false)?;
    std::fs::rename(&temporary, path)?;
    #[cfg(unix)]
    if let Ok(directory) = std::fs::File::open(home) {
        let _ = directory.sync_all();
    }
    Ok(())
}

/// Bind address used by the TUI when it auto-starts a missing daemon.
///
/// Without a saved network configuration the daemon keeps the historical
/// ephemeral loopback bind. Once the user saves network settings, the daemon
/// follows the saved scope and port.
pub fn resolve_tui_bind(home: &Path) -> io::Result<SocketAddr> {
    if network_config_exists(home)? {
        Ok(load_daemon_network_config(home)?.bind_address())
    } else {
        Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
    }
}

/// Bind address used by an explicit `daemon start` without `--bind`.
pub fn resolve_default_bind(home: &Path) -> io::Result<SocketAddr> {
    if network_config_exists(home)? {
        Ok(load_daemon_network_config(home)?.bind_address())
    } else {
        Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            DEFAULT_NETWORK_PORT,
        ))
    }
}

/// Local clients always discover the loopback endpoint, even when the daemon
/// listens on all interfaces for LAN access.
#[must_use]
pub fn discovery_endpoint(bound: SocketAddr) -> SocketAddr {
    if !bound.ip().is_unspecified() {
        return bound;
    }
    let loopback = match bound {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    };
    SocketAddr::new(loopback, bound.port())
}

/// Whether `address` may be bound given saved settings, generating the access
/// token when an authenticated LAN bind is requested.
pub fn authorize_bind(home: &Path, address: SocketAddr) -> io::Result<()> {
    if address.ip().is_loopback() {
        return Ok(());
    }
    if !address.ip().is_unspecified() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "network exposure binds a wildcard interface address (0.0.0.0 or ::) so local discovery stays loopback",
        ));
    }
    if !network_config_exists(home)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "network exposure requires daemon network settings with token authentication; \
             enable LAN access in TUI Settings → Network",
        ));
    }
    let config = load_daemon_network_config(home)?;
    if !config.listen_scope.is_lan() || !config.auth_required {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "network exposure requires LAN scope with token authentication enabled",
        ));
    }
    ensure_daemon_access_token(home)?;
    Ok(())
}

/// Primary non-loopback IPv4 addresses that can be used to reach this host.
///
/// Uses a UDP connect (no packets are sent) to learn the route-selected local
/// address; platforms without a default route simply return an empty list.
#[must_use]
pub fn local_lan_addresses() -> Vec<String> {
    let mut addresses = Vec::new();
    for target in ["8.8.8.8:80", "[2001:4860:4860::8888]:80"] {
        let bind = if target.starts_with('[') {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let Ok(socket) = UdpSocket::bind(bind) else {
            continue;
        };
        let Ok(()) = socket.connect(target) else {
            continue;
        };
        let Ok(local) = socket.local_addr() else {
            continue;
        };
        let ip = local.ip();
        if ip.is_unspecified() || ip.is_loopback() {
            continue;
        }
        let text = match ip {
            IpAddr::V4(ipv4) => ipv4.to_string(),
            IpAddr::V6(ipv6) => ipv6.to_string(),
        };
        if !addresses.contains(&text) {
            addresses.push(text);
        }
    }
    addresses
}

#[must_use]
pub fn lan_urls(port: u16) -> Vec<String> {
    if port == 0 {
        return Vec::new();
    }
    local_lan_addresses()
        .into_iter()
        .map(|address| {
            if address.contains(':') {
                format!("http://[{address}]:{port}")
            } else {
                format!("http://{address}:{port}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_loopback_with_auth_and_rate_limit() {
        let config = DaemonNetworkConfig::default();
        assert_eq!(config.listen_scope, DaemonListenScope::Loopback);
        assert_eq!(config.port, DEFAULT_NETWORK_PORT);
        assert!(config.auth_required);
        assert!(config.rate_limit);
        assert_eq!(
            config.bind_address(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_NETWORK_PORT)
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn lan_requires_auth_and_fixed_port() {
        let mut config = DaemonNetworkConfig {
            listen_scope: DaemonListenScope::Lan,
            ..DaemonNetworkConfig::default()
        };
        assert!(config.validate().is_ok());
        assert_eq!(
            config.bind_address(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DEFAULT_NETWORK_PORT)
        );
        config.auth_required = false;
        assert!(config.validate().unwrap_err().contains("鉴权"));
        config.auth_required = true;
        config.port = 0;
        assert!(config.validate().unwrap_err().contains("端口"));
        config.port = 80;
        assert!(config.validate().unwrap_err().contains("1024"));
        config.port = 65535;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn config_round_trips_with_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert!(!network_config_exists(home).unwrap());
        assert_eq!(
            load_daemon_network_config(home).unwrap(),
            DaemonNetworkConfig::default()
        );
        assert_eq!(
            resolve_tui_bind(home).unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
        );
        assert_eq!(
            resolve_default_bind(home).unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_NETWORK_PORT)
        );
        let config = DaemonNetworkConfig {
            version: 3,
            listen_scope: DaemonListenScope::Lan,
            port: 9000,
            auth_required: true,
            rate_limit: false,
        };
        save_daemon_network_config(home, &config).unwrap();
        assert!(network_config_exists(home).unwrap());
        assert_eq!(load_daemon_network_config(home).unwrap(), config);
        assert_eq!(
            resolve_tui_bind(home).unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 9000)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(network_config_path(home))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn config_rejects_symlinks_and_invalid_combinations() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("target"), network_config_path(home))
                .unwrap();
            assert_eq!(
                load_daemon_network_config(home).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            std::fs::remove_file(network_config_path(home)).unwrap();
        }
        let invalid = serde_json::json!({
            "version": 1,
            "listen_scope": "lan",
            "port": 8787,
            "auth_required": false,
            "rate_limit": true
        });
        std::fs::write(network_config_path(home), invalid.to_string()).unwrap();
        assert!(load_daemon_network_config(home).is_err());
    }

    #[test]
    fn access_tokens_are_generated_masked_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert_eq!(read_daemon_access_token(home).unwrap(), None);
        let token = ensure_daemon_access_token(home).unwrap();
        assert!(token.starts_with(ACCESS_TOKEN_PREFIX));
        assert_eq!(token.len(), ACCESS_TOKEN_PREFIX.len() + 32);
        assert_eq!(
            read_daemon_access_token(home).unwrap().as_deref(),
            Some(token.as_str())
        );
        assert_eq!(ensure_daemon_access_token(home).unwrap(), token);
        let preview = daemon_access_token_preview(&token);
        assert!(preview.starts_with("bld_") && preview.ends_with(&token[token.len() - 4..]));
        assert!(!preview.contains(&token[6..token.len() - 4]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(access_token_path(home))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
            std::fs::set_permissions(
                access_token_path(home),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
            assert_eq!(
                read_daemon_access_token(home).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }

    #[test]
    fn lan_binds_require_persisted_authenticated_network_settings() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let lan: SocketAddr = "0.0.0.0:8787".parse().unwrap();
        assert!(authorize_bind(home, "127.0.0.1:8787".parse().unwrap()).is_ok());
        assert_eq!(
            authorize_bind(home, lan).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            authorize_bind(home, "192.168.1.5:8787".parse().unwrap())
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(!network_config_exists(home).unwrap());
        let config = DaemonNetworkConfig {
            listen_scope: DaemonListenScope::Lan,
            ..DaemonNetworkConfig::default()
        };
        save_daemon_network_config(home, &config).unwrap();
        authorize_bind(home, lan).unwrap();
        assert!(read_daemon_access_token(home).unwrap().is_some());
    }

    #[test]
    fn discovery_uses_loopback_for_unspecified_binds_only() {
        assert_eq!(
            discovery_endpoint("0.0.0.0:8787".parse().unwrap()),
            "127.0.0.1:8787".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            discovery_endpoint("[::]:9000".parse().unwrap()),
            "[::1]:9000".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            discovery_endpoint("127.0.0.1:8787".parse().unwrap()),
            "127.0.0.1:8787".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            discovery_endpoint("192.168.1.5:8787".parse().unwrap()),
            "192.168.1.5:8787".parse::<SocketAddr>().unwrap()
        );
    }
}
