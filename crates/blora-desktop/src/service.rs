// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! User-scoped service definitions. Installers write these files; Blora does
//! not attempt to register machine-wide services or elevate permissions.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

pub const MACOS_LABEL: &str = "com.bloret.blora.daemon";
pub const SYSTEMD_UNIT: &str = "blora-daemon.service";
pub const WINDOWS_TASK: &str = "Blora Agent daemon";
pub const DESKTOP_LAUNCHER_ID: &str = "com.bloret.blora";

pub fn desktop_launcher_path(user_home: &Path) -> PathBuf {
    user_home
        .join(".local/share/applications")
        .join(format!("{DESKTOP_LAUNCHER_ID}.desktop"))
}

pub fn hicolor_icon_path(user_home: &Path, size: u32) -> PathBuf {
    user_home
        .join(".local/share/icons/hicolor")
        .join(format!("{size}x{size}/apps/{DESKTOP_LAUNCHER_ID}.png"))
}

/// XDG launcher for the desktop GUI. `Icon` uses an absolute PNG path so the
/// icon resolves even before GTK refreshes its icon-theme cache.
pub fn gui_desktop_entry(executable: &Path, icon_file: &Path) -> String {
    let escaped = executable.to_string_lossy().replace('%', "%%");
    let icon = icon_file.to_string_lossy();
    format!(
        "[Desktop Entry]\nType=Application\nName=Blora Agent\nComment=Blora Agent Desktop\nExec=\"{escaped}\"\nIcon={icon}\nTerminal=false\nCategories=Development;Network;\nStartupNotify=true\nStartupWMClass={DESKTOP_LAUNCHER_ID}\nX-Blora-Desktop=1\n"
    )
}

/// Register the Linux user-level `.desktop` entry and hicolor icons pointing
/// at the running desktop executable. Existing launchers from other packages
/// (without the `X-Blora-Desktop=1` marker) are left untouched.
pub fn ensure_desktop_launcher(
    executable: &Path,
    user_home: &Path,
    icons: &[(u32, &[u8])],
) -> Result<(), String> {
    let desktop_path = desktop_launcher_path(user_home);
    if let Ok(existing) = std::fs::read_to_string(&desktop_path) {
        if !existing.contains("X-Blora-Desktop=1") {
            return Ok(());
        }
    }
    let mut icon_target = None;
    for (size, bytes) in icons {
        let path = hicolor_icon_path(user_home, *size);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
        icon_target = Some(path);
    }
    let icon_file = icon_target.unwrap_or_else(|| hicolor_icon_path(user_home, 512));
    write_service_file(&desktop_path, &gui_desktop_entry(executable, &icon_file))
}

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
    let xml_escape = |value: &str| {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    };
    let command = xml_escape(&executable.to_string_lossy());
    let home = xml_escape(&home.to_string_lossy());
    format!(
        "<Task version=\"1.2\"><Triggers><LogonTrigger/></Triggers><Principals><Principal id=\"Author\"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals><Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit></Settings><Actions><Exec><Command>&quot;{command}&quot;</Command><Arguments>--home &quot;{home}&quot; daemon start --bind 127.0.0.1:0</Arguments></Exec></Actions></Task>\n"
    )
}

/// systemd activates the unit for the logged-in user. `Restart=on-failure`
/// lets an explicit `blora daemon stop` stay stopped while still restarting
/// crashes and unexpected exits.
pub fn systemd_user_unit(executable: &Path, home: &Path) -> String {
    let escaped = executable.to_string_lossy().replace('%', "%%");
    let home = home.to_string_lossy().replace('%', "%%");
    format!(
        "[Unit]\nDescription=Blora Agent background service\nAfter=default.target\n\n[Service]\nType=simple\nExecStart=\"{escaped}\" --home \"{home}\" daemon start --bind 127.0.0.1:0\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n"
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
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>{MACOS_LABEL}</string><key>ProgramArguments</key><array><string>{executable}</string><string>--home</string><string>{home}</string><string>daemon</string><string>start</string><string>--bind</string><string>127.0.0.1:0</string></array><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict></dict></plist>\n"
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

/// The platform-specific definition file written by `install` and `update`.
pub fn definition_path(user_home: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        return systemd_path(user_home);
    }
    #[cfg(target_os = "macos")]
    {
        return launch_agent_path(user_home);
    }
    #[cfg(target_os = "windows")]
    {
        return windows_task_path(user_home);
    }
    #[allow(unreachable_code)]
    user_home.join(".blora/service/blora-daemon")
}

/// True when this user already has a registered service definition.
pub fn is_registered(user_home: &Path) -> bool {
    std::fs::symlink_metadata(definition_path(user_home))
        .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .unwrap_or(false)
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

/// Rewrite the registered service so it points at a new release without
/// changing whether the service is currently running. Updaters stop the old
/// process first, call `update` to persist the new definition, and then call
/// `start` when the service was previously running.
pub fn update(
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
    let uid = Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|uid| uid.trim().to_owned())
        .filter(|uid| !uid.is_empty())
        .or_else(|| std::env::var("UID").ok())
        .unwrap_or_default();
    format!("gui/{uid}")
}

fn write_service_file(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);
    let nonce = NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("{}.{}.tmp", std::process::id(), nonce));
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
        let icon_file =
            Path::new("/home/alice/.local/share/icons/hicolor/512x512/apps/com.bloret.blora.png");
        let gui_entry = gui_desktop_entry(path, icon_file);
        assert!(gui_entry.contains("Exec=\"/opt/Blora Agent/bin/blora\""));
        let pct_entry = gui_desktop_entry(Path::new("/opt/100%/blora"), icon_file);
        assert!(pct_entry.contains("Exec=\"/opt/100%%/blora\""));
        assert!(gui_entry.contains(&format!("Icon={}", icon_file.display())));
        assert!(gui_entry.contains("Terminal=false"));
        assert!(gui_entry.contains("StartupWMClass=com.bloret.blora"));
        let unit = systemd_user_unit(path, home);
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains("127.0.0.1:0"));
        assert!(unit.contains("--home \"/home/alice/.blora\""));
        assert!(unit.contains("Restart=on-failure"));
        assert!(!unit.contains("Restart=always"));
        let plist = launch_agent(path, home);
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        assert!(
            plist.contains("<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>")
        );
        assert!(plist.contains(MACOS_LABEL));
        let task = windows_login_task(path, home);
        assert!(task.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(task.contains("--home &quot;/home/alice/.blora&quot;"));
        assert!(task.contains("<Command>&quot;/opt/Blora Agent/bin/blora&quot;</Command>"));
    }

    #[test]
    fn desktop_launcher_writes_hicolor_icons_and_preserves_foreign_files() {
        let root = tempfile::tempdir().unwrap();
        let user_home = root.path().join("user");
        let exe = Path::new("/opt/Blora Agent/bin/blora-desktop");
        let icons: [(u32, &[u8]); 2] = [(128, b"png-128"), (512, b"png-512")];
        ensure_desktop_launcher(exe, &user_home, &icons).unwrap();
        assert_eq!(
            std::fs::read(hicolor_icon_path(&user_home, 128)).unwrap(),
            b"png-128"
        );
        let entry = std::fs::read_to_string(desktop_launcher_path(&user_home)).unwrap();
        assert!(entry.contains("Exec=\"/opt/Blora Agent/bin/blora-desktop\""));
        assert!(entry.contains(&format!(
            "Icon={}",
            hicolor_icon_path(&user_home, 512).display()
        )));

        std::fs::write(desktop_launcher_path(&user_home), "foreign").unwrap();
        ensure_desktop_launcher(exe, &user_home, &icons).unwrap();
        assert_eq!(
            std::fs::read_to_string(desktop_launcher_path(&user_home)).unwrap(),
            "foreign"
        );
    }

    #[test]
    fn service_definition_is_resolved_in_the_user_home() {
        let user_home = Path::new("/home/alice");
        let path = definition_path(user_home);
        #[cfg(target_os = "linux")]
        assert_eq!(
            path,
            user_home.join(".config/systemd/user/blora-daemon.service")
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            path,
            user_home.join("Library/LaunchAgents/com.bloret.blora.daemon.plist")
        );
        #[cfg(target_os = "windows")]
        assert_eq!(path, user_home.join(".blora/service/blora-daemon.xml"));
        assert!(!is_registered(user_home));
    }

    #[test]
    fn windows_task_xml_escapes_reserved_characters() {
        let path = Path::new("C:/Program Files/Blora & Tools/blora.exe");
        let home = Path::new("C:/Users/A&B/.blora");
        let task = windows_login_task(path, home);
        assert!(task.contains(
            "<Command>&quot;C:/Program Files/Blora &amp; Tools/blora.exe&quot;</Command>"
        ));
        assert!(task.contains("--home &quot;C:/Users/A&amp;B/.blora&quot;"));
        assert!(!task.contains("--home '"));
    }
}
