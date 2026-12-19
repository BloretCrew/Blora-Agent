// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::{Path, PathBuf};

use crate::cli_schema::DesktopCommands;

pub(crate) fn dispatch(
    home: &Path,
    command: DesktopCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        DesktopCommands::Status { json } => {
            let service = blora_desktop::discover(home)?;
            let allowed = blora_desktop::maintenance_ready(&service);
            let value = serde_json::json!({
                "endpoint": service.endpoint.as_str(),
                "pid": service.pid,
                "idle": allowed.as_ref().is_ok_and(|idle| *idle),
                "error": allowed.err().map(|error| error.to_string()),
            });
            if json {
                println!("{value}");
            } else {
                println!(
                    "Blora desktop service: {} (pid {})",
                    service.endpoint, service.pid
                );
            }
            Ok(())
        }
        DesktopCommands::Maintenance { off } => {
            let service = blora_desktop::discover(home)?;
            if off {
                blora_desktop::set_maintenance(&service, false)?;
                println!("desktop maintenance disabled");
            } else {
                // The daemon checks activity under its admission lock. Do not
                // probe first and then set the flag, because a run could be
                // admitted between the two requests.
                blora_desktop::begin_update(&service)?;
                println!("desktop maintenance enabled");
            }
            Ok(())
        }
        DesktopCommands::Install {
            source,
            install_root,
            bin_dir,
        } => {
            let version = blora_desktop::lifecycle::install(
                &source,
                &lifecycle_paths(home, install_root, bin_dir)?,
                &blora_desktop::service::SystemCommandRunner,
                &blora_desktop::lifecycle::SystemDaemonControl,
                blora_desktop::lifecycle::LifecycleOptions::default(),
            )?;
            println!("desktop {version} installed");
            Ok(())
        }
        DesktopCommands::Update {
            source,
            install_root,
            bin_dir,
        } => {
            let version = blora_desktop::lifecycle::update(
                &source,
                &lifecycle_paths(home, install_root, bin_dir)?,
                &blora_desktop::service::SystemCommandRunner,
                &blora_desktop::lifecycle::SystemDaemonControl,
                blora_desktop::lifecycle::LifecycleOptions::default(),
            )?;
            println!("desktop updated to {version}");
            Ok(())
        }
        DesktopCommands::Rollback {
            install_root,
            bin_dir,
        } => {
            let version = blora_desktop::lifecycle::rollback(
                &lifecycle_paths(home, install_root, bin_dir)?,
                &blora_desktop::service::SystemCommandRunner,
                &blora_desktop::lifecycle::SystemDaemonControl,
                blora_desktop::lifecycle::LifecycleOptions::default(),
            )?;
            println!("desktop rolled back to {version}");
            Ok(())
        }
        DesktopCommands::Uninstall {
            purge_data,
            install_root,
            bin_dir,
        } => {
            blora_desktop::lifecycle::uninstall(
                &lifecycle_paths(home, install_root, bin_dir)?,
                &blora_desktop::service::SystemCommandRunner,
                &blora_desktop::lifecycle::SystemDaemonControl,
                purge_data,
                blora_desktop::lifecycle::LifecycleOptions::default(),
            )?;
            println!(
                "desktop uninstalled{}",
                if purge_data {
                    " and Blora home purged"
                } else {
                    " (user data kept)"
                }
            );
            Ok(())
        }
        DesktopCommands::Recover {
            install_root,
            bin_dir,
        } => {
            let recovered = blora_desktop::lifecycle::recover_interrupted(
                &lifecycle_paths(home, install_root, bin_dir)?,
                &blora_desktop::service::SystemCommandRunner,
                &blora_desktop::lifecycle::SystemDaemonControl,
                blora_desktop::lifecycle::LifecycleOptions::default(),
            )?;
            match recovered {
                Some(version) => println!("desktop recovered to {version}"),
                None => println!("desktop has no interrupted transaction"),
            }
            Ok(())
        }
    }
}

fn lifecycle_paths(
    home: &Path,
    install_root: Option<PathBuf>,
    bin_dir: Option<PathBuf>,
) -> Result<blora_desktop::lifecycle::InstallPaths, blora_desktop::lifecycle::LifecycleError> {
    let mut paths = blora_desktop::lifecycle::InstallPaths::defaults()?.with_home(home);
    if let Some(path) = install_root {
        paths = paths.with_install_root(path);
    }
    if let Some(path) = bin_dir {
        paths = paths.with_bin_dir(path);
    }
    Ok(paths)
}
