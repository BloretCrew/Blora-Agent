// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

struct DesktopDaemon {
    binary: PathBuf,
    home: PathBuf,
    workspace: PathBuf,
}

impl DesktopDaemon {
    fn command(&self, args: &[&str]) -> Output {
        Command::new(&self.binary)
            .arg("--home")
            .arg(&self.home)
            .arg("--workspace")
            .arg(&self.workspace)
            .args(args)
            .output()
            .expect("run CLI command")
    }

    fn start(&self) {
        let output = self.command(&["daemon", "start", "--background", "--bind", "127.0.0.1:0"]);
        assert!(
            output.status.success(),
            "background daemon start failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn stop(&self) {
        let output = self.command(&["daemon", "stop"]);
        assert!(
            output.status.success(),
            "daemon stop failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.home.join("daemon.json").exists() {
            assert!(Instant::now() < deadline, "daemon did not stop");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn discover(&self) -> blora_desktop::LocalService {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match blora_desktop::discover(&self.home) {
                Ok(service) => return service,
                Err(error) => {
                    assert!(
                        Instant::now() < deadline,
                        "daemon discovery failed: {error}"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }
}

impl Drop for DesktopDaemon {
    fn drop(&mut self) {
        let _ = self.command(&["daemon", "stop", "--stop-running"]);
    }
}

fn status(error: ureq::Error) -> u16 {
    match error {
        ureq::Error::Status(code, _) => code,
        ureq::Error::Transport(error) => panic!("unexpected transport error: {error}"),
    }
}

#[test]
fn desktop_ticket_bootstrap_and_maintenance_survive_daemon_restart() {
    let temp = tempfile::tempdir().expect("temporary root");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace).expect("create workspace");
    let daemon = DesktopDaemon {
        binary: PathBuf::from(env!("CARGO_BIN_EXE_blora")),
        home: temp.path().join("home"),
        workspace,
    };
    daemon.start();
    let service = daemon.discover();
    let endpoint = service.endpoint.as_str().trim_end_matches('/').to_owned();
    let control_token = std::fs::read_to_string(daemon.home.join("daemon.control"))
        .expect("read daemon control token");
    let control_token = control_token.trim();

    let bootstrap = blora_desktop::bootstrap_url(&service).expect("bootstrap URL");
    assert!(
        bootstrap
            .as_str()
            .starts_with(&format!("{endpoint}/desktop/session"))
    );
    assert!(!bootstrap.as_str().contains(control_token));
    assert!(
        bootstrap
            .query()
            .is_some_and(|query| query.contains("ticket="))
    );

    let agent = ureq::AgentBuilder::new().redirects(0).build();
    let redirected = match agent.get(bootstrap.as_str()).call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(error) => panic!("exchange desktop ticket: {error}"),
    };
    assert_eq!(redirected.status(), 303);
    assert_eq!(redirected.header("Location"), Some("/"));
    let set_cookie = redirected.header("Set-Cookie").expect("desktop cookie");
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned();

    let replay_status = status(
        agent
            .get(bootstrap.as_str())
            .call()
            .expect_err("replay rejected"),
    );
    assert_eq!(replay_status, 401);

    let sessions: Vec<serde_json::Value> = ureq::get(&format!("{endpoint}/api/sessions"))
        .set("Cookie", &cookie)
        .call()
        .expect("list sessions with desktop cookie")
        .into_json()
        .expect("decode sessions");
    assert!(sessions.is_empty());

    let index = ureq::get(&format!("{endpoint}/"))
        .set("Cookie", &cookie)
        .call()
        .expect("load web UI")
        .into_string()
        .expect("decode web UI");
    assert!(!index.contains(control_token));

    let created: serde_json::Value = ureq::post(&format!("{endpoint}/api/sessions"))
        .set("Cookie", &cookie)
        .send_json(serde_json::json!({
            "title": "desktop-flow",
            "workspace": daemon.workspace.to_string_lossy(),
            "mode": "code"
        }))
        .expect("create session")
        .into_json()
        .expect("decode session");
    let session_id = created["id"].as_str().expect("session id").to_owned();

    blora_desktop::begin_update(&service).expect("begin update maintenance");
    let run_status = status(
        ureq::post(&format!("{endpoint}/api/sessions/{session_id}/runs"))
            .set("Cookie", &cookie)
            .send_json(serde_json::json!({"prompt": "hello"}))
            .expect_err("run must be rejected during maintenance"),
    );
    assert_eq!(run_status, 409);

    let first_instance = service.instance_id.clone();
    daemon.stop();
    daemon.start();
    let restarted = daemon.discover();
    assert!(restarted.instance_id.is_some());
    assert_ne!(first_instance, restarted.instance_id);
    let status = blora_desktop::daemon_status(&restarted).expect("daemon status after restart");
    assert_eq!(status["maintenance"], true);
    assert!(!status.to_string().contains(control_token));

    blora_desktop::set_maintenance(&restarted, false).expect("disable maintenance");
    let status =
        blora_desktop::daemon_status(&restarted).expect("daemon status after maintenance off");
    assert_eq!(status["maintenance"], false);
}

fn assert_path_exists(path: &Path) {
    assert!(path.exists(), "missing {}", path.display());
}

#[test]
fn desktop_cli_status_reports_the_connected_service() {
    let temp = tempfile::tempdir().expect("temporary root");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace).expect("create workspace");
    let daemon = DesktopDaemon {
        binary: PathBuf::from(env!("CARGO_BIN_EXE_blora")),
        home: temp.path().join("home"),
        workspace,
    };
    daemon.start();
    daemon.discover();
    let output = daemon.command(&["desktop", "status", "--json"]);
    assert!(
        output.status.success(),
        "desktop status failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status json");
    assert_eq!(status["idle"], true);
    assert_path_exists(&daemon.home.join("daemon.json"));
}
