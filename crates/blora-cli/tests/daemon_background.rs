// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

struct DaemonHome {
    binary: PathBuf,
    home: PathBuf,
}

impl DaemonHome {
    fn command(&self, args: &[&str]) -> Output {
        Command::new(&self.binary)
            .arg("--home")
            .arg(&self.home)
            .args(args)
            .output()
            .expect("run CLI command")
    }
}

impl Drop for DaemonHome {
    fn drop(&mut self) {
        let _ = self.command(&["daemon", "stop", "--stop-running"]);
    }
}

#[test]
fn background_start_status_stop_releases_home_for_cli_runtime() {
    let temp = tempfile::tempdir().expect("temporary root");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace).expect("create workspace");
    let daemon = DaemonHome {
        binary: PathBuf::from(env!("CARGO_BIN_EXE_blora")),
        home,
    };

    let mut starter = Command::new(&daemon.binary)
        .arg("--home")
        .arg(&daemon.home)
        .arg("--workspace")
        .arg(&workspace)
        .args(["daemon", "start", "--background", "--bind", "127.0.0.1:0"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn background daemon starter");
    let discovery = daemon.home.join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if discovery.is_file() {
            break;
        }
        if let Some(status) = starter.try_wait().expect("check starter process") {
            panic!("starter exited before discovery was published: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not publish discovery"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    starter.kill().expect("SIGKILL starter after daemon spawn");
    let starter_status = starter.wait().expect("reap killed starter");
    assert!(!starter_status.success(), "starter should have been killed");

    let status_deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        let status = daemon.command(&["daemon", "status"]);
        if status.status.success() {
            break status;
        }
        assert!(
            Instant::now() < status_deadline,
            "daemon did not survive starter death: {}",
            String::from_utf8_lossy(&status.stderr)
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        status.status.success(),
        "daemon status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(String::from_utf8_lossy(&status.stdout).contains("daemon is ready"));

    let stopped = daemon.command(&["daemon", "stop"]);
    assert!(
        stopped.status.success(),
        "daemon stop failed: {}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert!(
        !daemon.home.join("daemon.json").exists(),
        "graceful stop must remove daemon discovery"
    );

    let list = daemon.command(&["session", "list"]);
    assert!(
        list.status.success(),
        "a regular CLI Runtime must acquire the released home: {}",
        String::from_utf8_lossy(&list.stderr)
    );
}
