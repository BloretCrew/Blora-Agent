// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::{Path, PathBuf};

use blora_types::update::{InstallMethodInfo, InstallMethodKind};

use crate::UpdaterOptions;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    Development,
    DesktopLifecycle {
        install_root: PathBuf,
    },
    DesktopBundle {
        exe_path: PathBuf,
    },
    Npm {
        package_dir: Option<PathBuf>,
        legacy_wrapper: bool,
        exe_path: PathBuf,
    },
    Standalone {
        exe_path: PathBuf,
    },
}

pub fn detect_install_method() -> InstallMethod {
    let home = std::env::var_os("BLORA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".blora")
        });
    let options = UpdaterOptions::from_env(home);
    detect_with_options(&options)
}

pub fn detect_with_options(options: &UpdaterOptions) -> InstallMethod {
    detect_for(
        &options.exe_path,
        &options.current_version,
        cfg!(debug_assertions),
        options.env_install_root.as_deref(),
        options.env_installer.as_deref(),
        options.env_npm_package_dir.as_deref(),
        options.env_npm_wrapper.as_deref(),
    )
}

pub fn detect_for(
    exe_path: &Path,
    current_version: &str,
    debug_build: bool,
    env_install_root: Option<&Path>,
    env_installer: Option<&str>,
    env_npm_package_dir: Option<&Path>,
    env_npm_wrapper: Option<&str>,
) -> InstallMethod {
    let canonical = exe_path
        .canonicalize()
        .unwrap_or_else(|_| exe_path.to_path_buf());
    let canonical_str = canonical.to_string_lossy().replace('\\', "/");

    if let Some(root) = env_install_root.filter(|p| !p.as_os_str().is_empty()) {
        if canonical_root(&canonical).is_some_and(|r| paths_equal(&r, root))
            || root.join("active.json").is_file()
        {
            return InstallMethod::DesktopLifecycle {
                install_root: root.to_path_buf(),
            };
        }
    }

    if let Some(root) = canonical_root(&canonical) {
        if root.join("active.json").is_file() {
            return InstallMethod::DesktopLifecycle { install_root: root };
        }
    }

    if is_npm_wrapper_hint(env_installer, env_npm_package_dir, &canonical_str) {
        let package_dir = env_npm_package_dir
            .map(Path::to_path_buf)
            .or_else(|| infer_npm_package_dir(&canonical));
        let legacy_wrapper = env_npm_wrapper != Some("2");
        return InstallMethod::Npm {
            package_dir,
            legacy_wrapper,
            exe_path: canonical,
        };
    }

    if is_desktop_bundle_path(&canonical_str) {
        return InstallMethod::DesktopBundle {
            exe_path: canonical,
        };
    }

    if current_version == "0.0.0" || debug_build || is_development_path(&canonical_str) {
        return InstallMethod::Development;
    }

    InstallMethod::Standalone {
        exe_path: canonical,
    }
}

fn is_npm_wrapper_hint(
    env_installer: Option<&str>,
    env_npm_dir: Option<&Path>,
    canonical_str: &str,
) -> bool {
    if env_installer.is_some_and(|v| v.eq_ignore_ascii_case("npm")) || env_npm_dir.is_some() {
        return true;
    }
    canonical_str.contains("node_modules/@bloret-crew/blora-agent/bin/")
}

fn infer_npm_package_dir(exe_path: &Path) -> Option<PathBuf> {
    exe_path
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    let a = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
    let b = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
    a == b
}

fn canonical_root(exe_path: &Path) -> Option<PathBuf> {
    let bin_dir = exe_path.parent()?;
    if bin_dir.file_name()?.to_str()? != "bin" {
        return None;
    }
    let version_dir = bin_dir.parent()?;
    let releases_dir = version_dir.parent()?;
    if releases_dir.file_name()?.to_str()? != "releases" {
        return None;
    }
    releases_dir.parent().map(Path::to_path_buf)
}

fn is_desktop_bundle_path(canonical_str: &str) -> bool {
    canonical_str.contains(".app/Contents/MacOS/") || canonical_str.contains("Contents/MacOS/blora")
}

fn is_development_path(canonical_str: &str) -> bool {
    canonical_str.contains("/target/debug/")
        || canonical_str.contains("/target/release/deps/")
        || canonical_str.contains("/target/debug/deps/")
        || (canonical_str.contains("/.cargo/bin/") && canonical_str.contains("debug"))
}

impl InstallMethod {
    pub fn kind(&self) -> InstallMethodKind {
        match self {
            Self::Development => InstallMethodKind::Development,
            Self::DesktopLifecycle { .. } => InstallMethodKind::DesktopLifecycle,
            Self::DesktopBundle { .. } => InstallMethodKind::DesktopBundle,
            Self::Npm { .. } => InstallMethodKind::Npm,
            Self::Standalone { .. } => InstallMethodKind::Standalone,
        }
    }

    pub fn supports_apply(&self) -> bool {
        matches!(
            self,
            Self::DesktopLifecycle { .. } | Self::Npm { .. } | Self::Standalone { .. }
        )
    }

    pub fn is_desktop_lifecycle(&self) -> bool {
        matches!(self, Self::DesktopLifecycle { .. })
    }

    pub fn uses_pointer_switch(&self) -> bool {
        matches!(
            self,
            Self::Npm {
                legacy_wrapper: false,
                ..
            }
        )
    }

    pub fn staged_bin_name(&self) -> &'static str {
        crate::bin_name()
    }

    pub fn asset_name(&self, version: &str) -> String {
        let prefix = if self.is_desktop_lifecycle() {
            "blora-desktop"
        } else {
            "blora"
        };
        let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
        format!(
            "{prefix}-{version}-{}-{}.{}",
            platform_os(),
            platform_arch(),
            ext
        )
    }

    pub fn info(&self) -> InstallMethodInfo {
        let (label, can_auto_apply, exe_path) = match self {
            Self::Development => (
                "源码 / 开发构建（不自动更新）".to_owned(),
                false,
                PathBuf::new(),
            ),
            Self::DesktopLifecycle { install_root } => (
                format!("桌面版（生命周期安装，目录 {}）", install_root.display()),
                true,
                install_root.clone(),
            ),
            Self::DesktopBundle { exe_path } => (
                "桌面安装包（请通过 DMG/NSIS 安装包更新）".to_owned(),
                false,
                exe_path.clone(),
            ),
            Self::Npm {
                legacy_wrapper,
                package_dir: _,
                exe_path,
            } => {
                let detail = if *legacy_wrapper {
                    "npm（旧版 wrapper，切换时将原地替换二进制）".to_owned()
                } else {
                    "npm（版本目录隔离切换）".to_owned()
                };
                (detail, true, exe_path.clone())
            }
            Self::Standalone { exe_path } => ("独立二进制".to_owned(), true, exe_path.clone()),
        };
        InstallMethodInfo {
            kind: self.kind(),
            label,
            can_auto_apply,
            exe_path: exe_path.to_string_lossy().into_owned(),
        }
    }

    pub fn new_binary_path(&self, staged_dir: &Path) -> PathBuf {
        staged_dir.join("bin").join(crate::bin_name())
    }
}

pub fn platform_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        "windows" => "windows",
        _ => "linux",
    }
}

pub fn platform_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        _ => "x86_64",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn detects_lifecycle_layout_from_active_json() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("desktop");
        let bin = root.join("releases/1.2.3/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("blora"), b"bin").unwrap();
        std::fs::write(root.join("active.json"), b"{}").unwrap();
        let method = detect_for(&bin.join("blora"), "1.2.3", false, None, None, None, None);
        assert!(matches!(method, InstallMethod::DesktopLifecycle { .. }));
        assert_eq!(
            method.asset_name("1.2.3"),
            format!(
                "blora-desktop-1.2.3-{}-{}.{}",
                platform_os(),
                platform_arch(),
                if cfg!(windows) { "zip" } else { "tar.gz" }
            )
        );
    }

    #[test]
    fn detects_npm_wrapper_and_legacy_modes() {
        let dir = tempdir().unwrap();
        let pkg = dir.path().join("node_modules/@bloret-crew/blora-agent");
        let bin = pkg.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("blora");
        std::fs::write(&exe, b"bin").unwrap();
        std::fs::write(
            pkg.join("package.json"),
            br#"{"name":"@bloret-crew/blora-agent"}"#,
        )
        .unwrap();

        let npm2 = detect_for(&exe, "27.0.0", false, None, None, None, Some("2"));
        assert_eq!(
            npm2,
            InstallMethod::Npm {
                package_dir: Some(pkg.clone()),
                legacy_wrapper: false,
                exe_path: exe.canonicalize().unwrap()
            }
        );

        let legacy = detect_for(&exe, "27.0.0", false, None, Some("npm"), Some(&pkg), None);
        assert!(matches!(
            legacy,
            InstallMethod::Npm {
                legacy_wrapper: true,
                ..
            }
        ));
    }

    #[test]
    fn debug_and_desktop_bundle_never_auto_apply() {
        let debug = detect_for(
            Path::new("/repo/target/debug/blora"),
            "27.0.0-beta.5",
            true,
            None,
            None,
            None,
            None,
        );
        assert!(!debug.supports_apply());

        let bundle = detect_for(
            Path::new("/Applications/Blora Agent.app/Contents/MacOS/blora"),
            "27.0.0",
            false,
            None,
            None,
            None,
            None,
        );
        assert!(matches!(bundle, InstallMethod::DesktopBundle { .. }));
        assert!(!bundle.supports_apply());
    }
}
