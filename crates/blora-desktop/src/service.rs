// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! User-scoped service definitions. Installers write these files; Blora does
//! not attempt to register machine-wide services or elevate permissions.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

pub const MACOS_LABEL: &str = "com.bloret.blora.daemon";
pub const SYSTEMD_UNIT: &str = "blora-daemon.service";
pub const WINDOWS_TASK: &str = "Blora Agent daemon";

/// Quote arguments into an XDG Desktop Entry Exec line. `%` expands fields in
/// desktop entries, so executable paths must escape it even without spaces.
pub fn desktop_entry(executable: &Path, icon: &str) -> String {
    let escaped = executable.to_string_lossy().replace('%', "%%");
    format!(
        "[Desktop Entry]\nType=Application\nName=Blora Agent\nComment=Blora Agent Desktop\nExec=\"{escaped}\"\nIcon={icon}\nTerminal=false\nCategories=Development;Network;\nStartupNotify=true\nActions=NewWindow;\n[Desktop Action NewWindow]\nName=New Window\nExec=\"{escaped}\"\n"
    )
}

/// Windows schedules the service in the interactive user's session without
/// requesting elevation. The login trigger and least-privilege principal make
/// it a per-user service rather than a machine-wide one.
pub fn windows_login_task(executable: &Path, home: &Path) -> String {
    let command = executable.to_string_lossy().replace('"', "\\\"");
    let home = home.to_string_lossy().replace('\'', "''");
    format!(
        "<Task version=\"1.2\"><Triggers><LogonTrigger/></Triggers><Principals><Principal id=\"Author\"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals><Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit></Settings><Actions><Exec><Command>\"{command}\"</Command><Arguments>--home '{home}' daemon start --bind 127.0.0.1:0</Arguments></Exec></Actions></Task>\n"
    )
}

/// systemd activates the unit for the logged-in user. `Restart=always` is
/// intentional: the desktop is only a client, and commands can reconnect to
/// the daemon while the window is closed.
pub fn systemd_user_unit(executable: &Path, home: &Path) -> String {
    let escaped = executable.to_string_lossy().replace('%', "%%");
    let home = home.to_string_lossy().replace('%', "%%");
    format!(
        "[Unit]\nDescription=Blora Agent background service\nAfter=default.target\n\n[Service]\nType=simple\nExecStart=\"{escaped}\" --home \"{home}\" daemon start --bind 127.0.0.1:0\nRestart=always\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n"
    )
}

pub fn launch_agent(executable: &Path, home: &Path) -> String {
    let escape = |path: &Path| {
        path.to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let executable = escape(executable);
    let home = escape(home);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>{MACOS_LABEL}</string><key>ProgramArguments</key><array><string>{executable}</string><string>--home</string><string>{home}</string><string>daemon</string><string>start</string><string>--bind</string><string>127.0.0.1:0</string></array><key>RunAtLoad</key><true/><key>KeepAlive</key><true/></dict></plist>\n"
    )
}

pub fn systemd_path(home: &Path) -> PathBuf {
    home.join(".config/systemd/user").join(SYSTEMD_UNIT)
}

pub fn launch_agent_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{MACOS_LABEL}.plist"))
}

pub fn windows_task_path(home: &Path) -> PathBuf {
    home.join(".blora/service/blora-daemon.xml")
}

pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<(), String>;
}

pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
        let status = Command::new(program)
            .args(args)
            .status()
            .map_err(|error| format!("{program}: {error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{program} exited with {status}"))
        }
    }
}

pub fn install(
    executable: &Path,
    home: &Path,
    user_home: &Path,
    runner: &dyn CommandRunner,
) -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    {
        let path = systemd_path(user_home);
        write_service_file(&path, &systemd_user_unit(executable, home))?;
        runner.run("systemctl", &["--user", "daemon-reload"])?;
        runner.run("systemctl", &["--user", "enable", "--now", SYSTEMD_UNIT])?;
        return Ok(path);
    }
    #[cfg(target_os = "macos")]
    {
        let path = launch_agent_path(user_home);
        write_service_file(&path, &launch_agent(executable, home))?;
        let domain = launch_domain();
        let _ = runner.run(
            "launchctl",
            &["bootout", &format!("{domain}/{MACOS_LABEL}")],
        );
        runner.run(
            "launchctl",
            &[
                "bootstrap",
                &domain,
                path.to_str().ok_or("invalid service path")?,
            ],
        )?;
        runner.run(
            "launchctl",
            &["kickstart", "-k", &format!("{domain}/{MACOS_LABEL}")],
        )?;
        return Ok(path);
    }
    #[cfg(target_os = "windows")]
    {
        let path = windows_task_path(user_home);
        write_service_file(&path, &windows_login_task(executable, home))?;
        runner.run(
            "schtasks",
            &[
                "/Create",
                "/TN",
                WINDOWS_TASK,
                "/XML",
                path.to_str().ok_or("invalid service path")?,
                "/F",
            ],
        )?;
        runner.run("schtasks", &["/Run", "/TN", WINDOWS_TASK])?;
        return Ok(path);
    }
    #[allow(unreachable_code)]
    Err("current platform has no user service".into())
}

pub fn uninstall(user_home: &Path, runner: &dyn CommandRunner) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let _ = runner.run("systemctl", &["--user", "disable", "--now", SYSTEMD_UNIT]);
        remove_service_file(&systemd_path(user_home))?;
        let _ = runner.run("systemctl", &["--user", "daemon-reload"]);
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let domain = launch_domain();
        let _ = runner.run(
            "launchctl",
            &["bootout", &format!("{domain}/{MACOS_LABEL}")],
        );
        return remove_service_file(&launch_agent_path(user_home));
    }
    #[cfg(target_os = "windows")]
    {
        let _ = runner.run("schtasks", &["/End", "/TN", WINDOWS_TASK]);
        let _ = runner.run("schtasks", &["/Delete", "/TN", WINDOWS_TASK, "/F"]);
        return remove_service_file(&windows_task_path(user_home));
    }
    #[allow(unreachable_code)]
    Err("current platform has no user service".into())
}

pub fn start(
    #[allow(unused_variables)] user_home: &Path,
    runner: &dyn CommandRunner,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return runner.run("systemctl", &["--user", "start", SYSTEMD_UNIT]);
    #[cfg(target_os = "macos")]
    {
        let domain = launch_domain();
        let service = format!("{domain}/{MACOS_LABEL}");
        if runner
            .run("launchctl", &["kickstart", "-k", &service])
            .is_err()
        {
            // `stop` unloads the LaunchAgent via `bootout`, so a later start
            // must bootstrap it from the registered plist before kickstarting.
            let path = launch_agent_path(user_home);
            let plist = path
                .to_str()
                .ok_or_else(|| "invalid LaunchAgent path".to_owned())?;
            runner.run("launchctl", &["bootstrap", &domain, plist])?;
            return runner.run("launchctl", &["kickstart", "-k", &service]);
        }
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    return runner.run("schtasks", &["/Run", "/TN", WINDOWS_TASK]);
    #[allow(unreachable_code)]
    Err("current platform has no user service".into())
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use std::cell::RefCell;

    struct FailingKickstart {
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl CommandRunner for FailingKickstart {
        fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
            self.calls.borrow_mut().push((
                program.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            ));
            if args.first() == Some(&"kickstart") && self.calls.borrow().len() == 1 {
                return Err("service not loaded".into());
            }
            Ok(())
        }
    }

    #[test]
    fn start_rebootstraps_an_agent_unloaded_by_stop() {
        let runner = FailingKickstart {
            calls: RefCell::new(Vec::new()),
        };
        start(Path::new("/home/alice"), &runner).unwrap();
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].1[0], "kickstart");
        assert_eq!(calls[1].1[0], "bootstrap");
        assert!(calls[1].1[2].ends_with("com.bloret.blora.daemon.plist"));
        assert_eq!(calls[2].1[0], "kickstart");
    }
}

pub fn stop(runner: &dyn CommandRunner) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return runner.run("systemctl", &["--user", "stop", SYSTEMD_UNIT]);
    #[cfg(target_os = "macos")]
    {
        // `bootout` unloads the agent; that is intentional here so launchd
        // cannot restart it while the updater is replacing the release. The
        // matching start path re-bootstraps it from the registered plist.
        return runner.run(
            "launchctl",
            &["bootout", &format!("{}/{MACOS_LABEL}", launch_domain())],
        );
    }
    #[cfg(target_os = "windows")]
    return runner.run("schtasks", &["/End", "/TN", WINDOWS_TASK]);
    #[allow(unreachable_code)]
    Err("current platform has no user service".into())
}

#[cfg(target_os = "macos")]
fn launch_domain() -> String {
    format!("gui/{}", std::env::var("UID").unwrap_or_default())
}

fn write_service_file(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temporary, contents).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, path).map_err(|error| error.to_string())?;
    Ok(())
}

fn remove_service_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_units_do_not_enable_machine_wide_services() {
        let path = Path::new("/opt/Blora Agent/bin/blora");
        let home = Path::new("/home/alice/.blora");
        assert!(desktop_entry(path, "blora").contains("Exec=\"/opt/Blora Agent/bin/blora\""));
        let unit = systemd_user_unit(path, home);
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains("127.0.0.1:0"));
        assert!(unit.contains("--home \"/home/alice/.blora\""));
        let plist = launch_agent(path, home);
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        assert!(plist.contains(MACOS_LABEL));
        let task = windows_login_task(path, home);
        assert!(task.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(task.contains("--home '/home/alice/.blora'"));
    }
}
