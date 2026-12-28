// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared wire types for the Blora self-update system.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    Staged,
    Notify,
    Off,
}

impl Default for UpdateMode {
    fn default() -> Self {
        Self::Staged
    }
}

impl std::fmt::Display for UpdateMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Staged => "staged",
            Self::Notify => "notify",
            Self::Off => "off",
        })
    }
}

impl std::str::FromStr for UpdateMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "staged" => Ok(Self::Staged),
            "notify" => Ok(Self::Notify),
            "off" => Ok(Self::Off),
            other => Err(format!(
                "invalid update mode '{other}'; expected staged, notify, or off"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
    Beta,
}

impl Default for UpdateChannel {
    fn default() -> Self {
        Self::Stable
    }
}

impl std::fmt::Display for UpdateChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        })
    }
}

impl std::str::FromStr for UpdateChannel {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            other => Err(format!(
                "invalid update channel '{other}'; expected stable or beta"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateConfig {
    #[serde(default)]
    pub mode: UpdateMode,
    #[serde(default)]
    pub channel: UpdateChannel,
    #[serde(default = "default_interval_hours")]
    pub check_interval_hours: u64,
    #[serde(default)]
    pub dismissed_version: Option<String>,
}

fn default_interval_hours() -> u64 {
    6
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            mode: UpdateMode::Staged,
            channel: UpdateChannel::Stable,
            check_interval_hours: default_interval_hours(),
            dismissed_version: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    Idle,
    Checking,
    Downloading,
    Verifying,
    Staged,
    Applying,
    Applied,
    Failed,
}

impl std::fmt::Display for UpdatePhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Staged => "staged",
            Self::Applying => "applying",
            Self::Applied => "applied",
            Self::Failed => "failed",
        })
    }
}

impl UpdatePhase {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading | Self::Verifying | Self::Applying
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallMethodKind {
    Development,
    DesktopLifecycle,
    DesktopBundle,
    Npm,
    Standalone,
}

impl std::fmt::Display for InstallMethodKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Development => "development",
            Self::DesktopLifecycle => "desktop-lifecycle",
            Self::DesktopBundle => "desktop-bundle",
            Self::Npm => "npm",
            Self::Standalone => "standalone",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallMethodInfo {
    pub kind: InstallMethodKind,
    pub label: String,
    pub can_auto_apply: bool,
    pub exe_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct UpdateRuntimeState {
    #[serde(default)]
    pub phase: Option<UpdatePhase>,
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub available_version: Option<String>,
    #[serde(default)]
    pub staged_version: Option<String>,
    #[serde(default)]
    pub previous_version: Option<String>,
    #[serde(default)]
    pub release_url: Option<String>,
    #[serde(default)]
    pub release_notes: Option<String>,
    #[serde(default)]
    pub last_checked_at: Option<u64>,
    #[serde(default)]
    pub last_applied_at: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub failure_version: Option<String>,
    #[serde(default)]
    pub failure_attempts: u32,
    #[serde(default)]
    pub progress_percent: Option<u8>,
    #[serde(default)]
    pub rate_limit_reset_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub current_version: String,
    pub config: UpdateConfig,
    pub install_method: InstallMethodInfo,
    pub runtime: UpdateRuntimeState,
    #[serde(default)]
    pub auto_update_disabled: bool,
    #[serde(default)]
    pub staged_path: Option<String>,
    #[serde(default)]
    pub supports_apply: bool,
}
