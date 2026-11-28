// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(unix)]

use blora_runtime::Runtime;
use blora_storage::{CreateSession, SqliteStore};
use blora_types::Mode;
use portable_pty::{CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::process::{Child, Command};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct DaemonChild(Child);

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires cargo build -p blora-cli; starts daemon on-demand and runs the viewer in a PTY"]
fn explicit_attach_starts_daemon_on_demand() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .join("blora");
    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(&binary);
    command.arg("--home");
    command.arg(&home);
    command.arg("--workspace");
    command.arg(&workspace);
    command.arg("daemon");
    command.arg("attach");
    command.env("TERM", "xterm-256color");
    let mut viewer = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(size) = reader.read(&mut buffer) {
            if size == 0 || tx.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut parser = vt100::Parser::new(24, 100, 0);
    let wait_for = |needle: &str, parser: &mut vt100::Parser| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(100)) {
                parser.process(&bytes);
            }
            if parser.screen().contents().contains(needle) {
                return;
            }
        }
        panic!("missing {needle:?}: {}", parser.screen().contents());
    };
    wait_for("Blora daemon viewer", &mut parser);
    assert!(home.join("daemon.json").is_file());
    writer.write_all(b"c").unwrap();
    writer.write_all(b"lifecycle viewer session").unwrap();
    writer.write_all(b"\r").unwrap();
    writer.flush().unwrap();
    wait_for("lifecycle viewer session", &mut parser);
    let discovery: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.join("daemon.json")).unwrap()).unwrap();
    let endpoint = discovery["endpoint"].as_str().unwrap();
    let token = std::fs::read_to_string(home.join("daemon.control")).unwrap();
    let sessions: serde_json::Value = ureq::get(&format!("http://{endpoint}/api/sessions"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    let session_id = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["title"] == "lifecycle viewer session")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    ureq::post(&format!(
        "http://{endpoint}/api/sessions/{session_id}/archive"
    ))
    .set("Authorization", &format!("Bearer {token}"))
    .send_json(serde_json::json!({}))
    .unwrap();
    writer.write_all(b"R").unwrap();
    writer.flush().unwrap();
    wait_for("archived", &mut parser);
    writer.write_all(b"u").unwrap();
    writer.flush().unwrap();
    wait_for("已恢复会话", &mut parser);
    writer.write_all(b"f").unwrap();
    writer.flush().unwrap();
    wait_for("已 fork 并选中新会话", &mut parser);
    let sessions: serde_json::Value = ureq::get(&format!("http://{endpoint}/api/sessions"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .unwrap()
        .into_json()
        .unwrap();
    assert!(sessions.as_array().unwrap().len() >= 2);
    writer.write_all(b"q2").unwrap();
    writer.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = viewer.try_wait().unwrap() {
            assert!(status.success(), "viewer exited unsuccessfully: {status}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "viewer did not exit: {}",
            parser.screen().contents()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let status = Command::new(&binary)
        .arg("--home")
        .arg(&home)
        .arg("daemon")
        .arg("status")
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "on-demand daemon should remain running after viewer exits: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let stopped = Command::new(&binary)
        .arg("--home")
        .arg(&home)
        .arg("daemon")
        .arg("stop")
        .output()
        .unwrap();
    assert!(
        stopped.status.success(),
        "stop auto-started daemon: {}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert!(!home.join("daemon.json").exists());
}

#[test]
#[ignore = "requires cargo build -p blora-cli; verifies interrupted recovery through the viewer in a PTY"]
fn viewer_requires_history_review_before_ack_and_replacement_run() {
    recovery_pty(false);
}

#[test]
#[ignore = "requires cargo build -p blora-cli; verifies interrupted recovery in the main TUI"]
fn main_daemon_tui_requires_recovery_review() {
    recovery_pty(true);
}

fn recovery_pty(main_tui: bool) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let session_id = {
        let runtime = Runtime::new(SqliteStore::open(home.join("state.sqlite")).unwrap());
        let session = runtime
            .create_session(CreateSession {
                title: Some("interrupted-recovery-pty".to_owned()),
                workspace_path: workspace.display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime
            .reserve_run_request(&session, "req_interrupted_pty", "prompt-hash")
            .unwrap();
        session.to_string()
    };
    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .join("blora");
    let daemon = Command::new(&binary)
        .arg("--home")
        .arg(&home)
        .arg("--workspace")
        .arg(&workspace)
        .args(["daemon", "start", "--bind", "127.0.0.1:0"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut daemon = DaemonChild(daemon);
    let discovery = home.join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !discovery.is_file() {
        assert!(
            Instant::now() < deadline,
            "daemon did not publish discovery"
        );
        assert!(
            daemon.0.try_wait().unwrap().is_none(),
            "daemon exited before ready"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&discovery).unwrap()).unwrap();
    let endpoint = record["endpoint"].as_str().unwrap();
    let token = std::fs::read_to_string(home.join("daemon.control")).unwrap();
    let recovered: serde_json::Value = ureq::get(&format!(
        "http://{endpoint}/api/sessions/{session_id}/runs/req_interrupted_pty"
    ))
    .set("Authorization", &format!("Bearer {token}"))
    .call()
    .unwrap()
    .into_json()
    .unwrap();
    assert_eq!(recovered["status"], "interrupted");

    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(&binary);
    command.arg("--home");
    command.arg(&home);
    if main_tui {
        for arg in ["tui", "--backend", "daemon"] {
            command.arg(arg);
        }
    } else {
        command.arg("daemon");
        command.arg("attach");
    }
    command.env("TERM", "xterm-256color");
    let mut viewer = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(size) = reader.read(&mut buffer) {
            if size == 0 || tx.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut parser = vt100::Parser::new(24, 100, 0);
    let wait_for = |needle: &str, parser: &mut vt100::Parser| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(100)) {
                parser.process(&bytes);
            }
            if parser.screen().contents().contains(needle) {
                return;
            }
        }
        panic!("missing {needle:?}: {}", parser.screen().contents());
    };
    if main_tui {
        wait_for("中断结果未知", &mut parser);
        send_to_pty(&mut writer, b"/mock\r");
        wait_for("Mock: true", &mut parser);
        send_to_pty(&mut writer, b"must not run\r");
        wait_for("必须先用 /recovery", &mut parser);
        send_to_pty(&mut writer, &[127; 12]);
        send_to_pty(&mut writer, b"/recovery confirm\r");
        wait_for("打开核对清单", &mut parser);
        send_to_pty(&mut writer, b"/recovery\r");
        wait_for("/recovery confirm", &mut parser);
        send_to_pty(&mut writer, b"/recovery confirm\r");
        wait_for("已记录人工核对声明", &mut parser);
        send_to_pty(&mut writer, b"reviewed replacement run\r");
    } else {
        wait_for("Blora daemon viewer", &mut parser);
        writer.write_all(b"\r").unwrap();
        writer.flush().unwrap();
        wait_for("interrupted run", &mut parser);
        writer.write_all(b"!").unwrap();
        writer.flush().unwrap();
        wait_for("请先按 h", &mut parser);
        writer.write_all(b"h").unwrap();
        writer.flush().unwrap();
        wait_for("canonical history", &mut parser);
        writer.write_all(b"!").unwrap();
        writer.flush().unwrap();
        wait_for("请确认已逐项检查", &mut parser);
        writer.write_all(b"y").unwrap();
        writer.flush().unwrap();
        wait_for("已记录你声明检查过", &mut parser);
        writer.write_all(b"p").unwrap();
        writer.write_all(b"reviewed replacement run").unwrap();
        writer.write_all(b"\r").unwrap();
        writer.flush().unwrap();
    }
    wait_for("succeeded", &mut parser);

    let old_status: serde_json::Value = ureq::get(&format!(
        "http://{endpoint}/api/sessions/{session_id}/runs/req_interrupted_pty"
    ))
    .set("Authorization", &format!("Bearer {token}"))
    .call()
    .unwrap()
    .into_json()
    .unwrap();
    let replacement_id = old_status["recovery_replacement_request_id"]
        .as_str()
        .expect("the recovery event binds a replacement request ID");
    let replacement: serde_json::Value = ureq::get(&format!(
        "http://{endpoint}/api/sessions/{session_id}/runs/{replacement_id}"
    ))
    .set("Authorization", &format!("Bearer {token}"))
    .call()
    .unwrap()
    .into_json()
    .unwrap();
    assert_eq!(replacement["status"], "succeeded");
    let history: serde_json::Value = ureq::get(&format!(
        "http://{endpoint}/api/sessions/{session_id}/events/history?after=0&limit=200"
    ))
    .set("Authorization", &format!("Bearer {token}"))
    .call()
    .unwrap()
    .into_json()
    .unwrap();
    let audit = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "run.recovery.acknowledged")
        .expect("canonical recovery audit event");
    assert_eq!(audit["payload"]["request_id"], "req_interrupted_pty");
    assert_eq!(audit["payload"]["replacement_request_id"], replacement_id);
    assert_eq!(audit["payload"]["side_effects_verified"], false);
    assert_eq!(audit["payload"]["history_reviewed"], true);
    assert_eq!(audit["payload"]["tool_evidence_reviewed"], true);
    assert_eq!(audit["payload"]["workspace_reviewed"], true);
    assert_eq!(audit["payload"]["external_systems_reviewed"], true);

    send_to_pty(&mut writer, if main_tui { b"/quit\r" } else { b"q2" });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = viewer.try_wait().unwrap() {
            assert!(status.success(), "viewer exited unsuccessfully: {status}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "viewer did not exit: {}",
            parser.screen().contents()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    ureq::post(&format!("http://{endpoint}/daemon/stop"))
        .set("X-Blora-Daemon-Control", &token)
        .send_json(serde_json::json!({"stop_running":false}))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while daemon.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "daemon did not stop");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "requires cargo build -p blora-cli; runs the default main daemon TUI in a PTY"]
fn default_entry_attaches_to_existing_daemon_and_runs_a_session() {
    existing_daemon_viewer_uses_session_backend(&[], true);
}

#[test]
#[ignore = "requires cargo build -p blora-cli; runs the main daemon TUI in a PTY"]
fn explicit_tui_daemon_backend_runs_a_session() {
    existing_daemon_viewer_uses_session_backend(&["tui", "--backend", "daemon"], true);
}

#[test]
#[ignore = "requires cargo build -p blora-cli; runs the compatibility viewer in a PTY"]
fn explicit_daemon_attach_runs_the_compatibility_viewer() {
    existing_daemon_viewer_uses_session_backend(&["daemon", "attach"], false);
}

fn existing_daemon_viewer_uses_session_backend(args: &[&str], main_tui: bool) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let edit_file = workspace.join("edit.txt");
    std::fs::write(&edit_file, "base").unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(&workspace)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    if main_tui {
        git(&["init"]);
        git(&["config", "user.name", "PTY Test"]);
        git(&["config", "user.email", "pty@example.invalid"]);
        git(&["add", "edit.txt"]);
        git(&["commit", "-m", "pty git base"]);
        std::fs::write(workspace.join(".git/info/exclude"), "/.blora/\n").unwrap();
    }

    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .join("blora");

    let daemon = Command::new(&binary)
        .arg("--home")
        .arg(&home)
        .arg("--workspace")
        .arg(&workspace)
        .args(["daemon", "start", "--bind", "127.0.0.1:0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut daemon = DaemonChild(daemon);
    let stderr = daemon.0.stderr.take().unwrap();
    let stderr_text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let captured = stderr_text.clone();
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stderr);
        let mut text = String::new();
        let _ = reader.read_to_string(&mut text);
        *captured.lock().unwrap() = text;
    });
    let discovery = home.join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !discovery.exists() {
        assert!(Instant::now() < deadline, "daemon did not start");
        if let Some(status) = daemon.0.try_wait().unwrap() {
            panic!(
                "daemon exited during startup: {status}; {}",
                stderr_text.lock().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&discovery).unwrap()).unwrap();
    let endpoint = record["endpoint"].as_str().unwrap();
    let token = std::fs::read_to_string(home.join("daemon.control")).unwrap();
    let created: serde_json::Value = ureq::post(&format!("http://{endpoint}/api/sessions"))
        .set("Authorization", &format!("Bearer {token}"))
        .send_json(serde_json::json!({
            "title":"default-viewer-pty",
            "workspace":workspace.display().to_string()
        }))
        .unwrap()
        .into_json()
        .unwrap();
    let session_id = created["id"].as_str().unwrap();

    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(&binary);
    command.arg("--home");
    command.arg(&home);
    for arg in args {
        command.arg(arg);
    }
    command.env("TERM", "xterm-256color");
    let mut viewer = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(size) = reader.read(&mut buffer) {
            if size == 0 || tx.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut parser = vt100::Parser::new(24, 100, 0);
    let wait_for = |needle: &str, parser: &mut vt100::Parser| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(100)) {
                parser.process(&bytes);
            }
            if parser.screen().contents().contains(needle) {
                return;
            }
        }
        panic!("missing {needle:?}: {}", parser.screen().contents());
    };
    if main_tui {
        wait_for("已附着 daemon 会话", &mut parser);
        assert!(!parser.screen().contents().contains("Blora daemon viewer"));
        send_to_pty(&mut writer, b"/mock\r");
        wait_for("Mock: true", &mut parser);
        send_to_pty(&mut writer, b"main daemon transcript\r");
        wait_for("succeeded", &mut parser);
        let client = blora_tui::daemon_client::DaemonClient::connect_with_token(
            endpoint.parse().unwrap(),
            Some(token.clone()),
        )
        .unwrap();
        let snapshot = client.show_session(session_id).unwrap();
        assert!(
            snapshot
                .transcript
                .iter()
                .any(|item| item.text.contains("main daemon transcript"))
        );
        client
            .submit_run(session_id, "req_other_client", "other client event", true)
            .unwrap();
        wait_for("other client event", &mut parser);
        send_to_pty(&mut writer, b"/edit edit.txt\r");
        wait_for("edit.txt", &mut parser);
        for _ in 0..6 {
            send_to_pty(&mut writer, b"\x1b[C");
        }
        send_to_pty(&mut writer, b"-saved\x13");
        wait_for("已保存 edit.txt", &mut parser);
        assert_eq!(std::fs::read_to_string(&edit_file).unwrap(), "base-saved");
        std::fs::write(&edit_file, "outside change").unwrap();
        send_to_pty(&mut writer, b"-draft\x13");
        wait_for("草稿仍保留", &mut parser);
        assert_eq!(
            std::fs::read_to_string(&edit_file).unwrap(),
            "outside change"
        );
        for _ in 0..6 {
            send_to_pty(&mut writer, b"\x7f");
        }
        send_to_pty(&mut writer, b"\x1b");
        std::thread::sleep(Duration::from_millis(150));
        let nested = workspace.join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(nested.join("nested-file.txt"), "nested file text").unwrap();
        send_to_pty(&mut writer, b"/files\r");
        wait_for("nested/", &mut parser);
        assert!(
            !parser
                .screen()
                .contents()
                .lines()
                .any(|line| line.trim().starts_with("› .git/") || line.trim().starts_with(".git/")),
            "{}",
            parser.screen().contents()
        );
        // .blora is the first directory and nested is the second.
        send_to_pty(&mut writer, b"\x1b[B");
        send_to_pty(&mut writer, b"\r");
        wait_for("nested-file.txt", &mut parser);
        send_to_pty(&mut writer, b"\r");
        wait_for("nested file text", &mut parser);
        send_to_pty(&mut writer, b"\x06file\r");
        wait_for("1/1 Enter", &mut parser);
        send_to_pty(&mut writer, b"\x1b");
        wait_for("^S保存", &mut parser);
        send_to_pty(&mut writer, b"\x1b[17~");
        wait_for("文件 /nested", &mut parser);
        send_to_pty(&mut writer, b"\x7f");
        wait_for("nested/", &mut parser);
        send_to_pty(&mut writer, b"\x1b");
        wait_for("已返回会话", &mut parser);
        std::fs::remove_file(nested.join("nested-file.txt")).unwrap();
        std::fs::remove_dir(nested).unwrap();
        std::fs::write(workspace.join("excluded.txt"), "leave this file out").unwrap();
        send_to_pty(&mut writer, b"/git\r");
        wait_for("提交 2 个更改", &mut parser);
        send_to_pty(&mut writer, b"d");
        wait_for("outside change", &mut parser);
        send_to_pty(&mut writer, b"\x1b[C");
        wait_for("pty git base", &mut parser);
        send_to_pty(&mut writer, b"\x1b[D");
        send_to_pty(&mut writer, b"\x1b[B");
        wait_for("leave this file out", &mut parser);
        send_to_pty(&mut writer, b" ");
        wait_for("提交 1 个更改", &mut parser);
        send_to_pty(&mut writer, b"mselected daemon file\r\r");
        wait_for("确认操作？y 确认", &mut parser);
        send_to_pty(&mut writer, b"n");
        wait_for("未执行 Git 操作", &mut parser);
        assert_eq!(git(&["log", "-1", "--format=%s"]).trim(), "pty git base");
        send_to_pty(&mut writer, b"\x1b[D");
        send_to_pty(&mut writer, b"\x1b[D");
        send_to_pty(&mut writer, b"\r");
        wait_for("确认操作？y 确认", &mut parser);
        send_to_pty(&mut writer, b"y");
        wait_for("1 file changed", &mut parser);
        let deadline = Instant::now() + Duration::from_secs(10);
        while git(&["log", "-1", "--format=%s"]).trim() != "selected daemon file" {
            assert!(
                Instant::now() < deadline,
                "confirmed Git commit was not recorded"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            git(&["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]),
            "edit.txt\n"
        );
        assert_eq!(git(&["status", "--porcelain"]), "?? excluded.txt\n");
        send_to_pty(&mut writer, b"\x1b");
        std::thread::sleep(Duration::from_millis(300));
        send_to_pty(&mut writer, b"/new\r");
        wait_for("已附着 daemon 会话", &mut parser);
        let deadline = Instant::now() + Duration::from_secs(10);
        let new_id = loop {
            let sessions = client.list_session_summaries().unwrap();
            if let Some(new) = sessions.iter().find(|row| row.id != session_id) {
                break new.id.clone();
            }
            assert!(
                Instant::now() < deadline,
                "main TUI did not create a daemon session"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        wait_for(&new_id, &mut parser);
        send_to_pty(&mut writer, b"/quit\r");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = viewer.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline, "main daemon TUI did not exit");
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(client.show_session(&new_id).is_ok());
        ureq::post(&format!("http://{endpoint}/daemon/stop"))
            .set("X-Blora-Daemon-Control", &token)
            .send_json(serde_json::json!({"stop_running":false}))
            .unwrap();
        return;
    }
    wait_for("Blora daemon viewer", &mut parser);
    send_to_pty(&mut writer, b"\r");
    wait_for("SSE cursor", &mut parser);
    send_to_pty(&mut writer, b"f");
    wait_for("Workspace ·", &mut parser);
    send_to_pty(&mut writer, b"\r");
    wait_for("文件预览：edit.txt", &mut parser);
    send_to_pty(&mut writer, b"e");
    for _ in 0..4 {
        send_to_pty(&mut writer, b"\x1b[C");
    }
    send_to_pty(&mut writer, b"-saved");
    send_to_pty(&mut writer, b"\x13");
    wait_for("已保存 edit.txt", &mut parser);
    assert_eq!(std::fs::read_to_string(&edit_file).unwrap(), "base-saved");
    std::fs::write(&edit_file, "external change").unwrap();
    send_to_pty(&mut writer, b"-draft");
    send_to_pty(&mut writer, b"\x13");
    wait_for("草稿仍保留", &mut parser);
    assert_eq!(
        std::fs::read_to_string(&edit_file).unwrap(),
        "external change"
    );
    send_to_pty(&mut writer, b"\x11");
    send_to_pty(&mut writer, b"\r");
    wait_for("Workspace ·", &mut parser);
    send_to_pty(&mut writer, b"\x1b");
    wait_for("Session ·", &mut parser);
    let editor_state: serde_json::Value = ureq::get(&format!(
        "http://{endpoint}/api/sessions/{session_id}/tui/editor-workspace"
    ))
    .set("Authorization", &format!("Bearer {token}"))
    .call()
    .unwrap()
    .into_json()
    .unwrap();
    let editor_state: serde_json::Value =
        serde_json::from_str(editor_state["state"].as_str().unwrap()).unwrap();
    assert_eq!(editor_state["active"], "edit.txt");
    assert_eq!(editor_state["documents"][0]["path"], "edit.txt");
    send_to_pty(&mut writer, b"M");
    wait_for("Session mode", &mut parser);
    send_to_pty(&mut writer, b"\x1b[B\x1b[B");
    send_to_pty(&mut writer, b"\r");
    wait_for("session mode 已切换为 Agent", &mut parser);
    let changed_mode = ureq::get(&format!("http://{endpoint}/api/sessions/{session_id}"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .unwrap()
        .into_json::<serde_json::Value>()
        .unwrap();
    assert_eq!(changed_mode["mode"], "agent");
    send_to_pty(&mut writer, b"U");
    wait_for("Usage activity", &mut parser);
    wait_for("总 token  0", &mut parser);
    send_to_pty(&mut writer, b"\x1b[C");
    wait_for("暂无模型用量", &mut parser);
    send_to_pty(&mut writer, b"\x1b");
    wait_for("Session ·", &mut parser);
    send_to_pty(&mut writer, b"p");
    send_to_pty(&mut writer, b"default viewer run");
    send_to_pty(&mut writer, b"\r");
    wait_for("succeeded", &mut parser);
    let transcript = ureq::get(&format!("http://{endpoint}/api/sessions/{session_id}"))
        .set("Authorization", &format!("Bearer {token}"))
        .call()
        .unwrap()
        .into_json::<serde_json::Value>()
        .unwrap();
    assert!(
        transcript["transcript"]
            .to_string()
            .contains("default viewer run")
    );
    let client = blora_tui::daemon_client::DaemonClient::connect_with_token(
        endpoint.parse().unwrap(),
        Some(token.clone()),
    )
    .unwrap();
    let typed_id = blora_types::SessionId::parse(session_id).unwrap();
    let watermark = transcript["last_sequence"].as_u64().unwrap();
    let projection = client
        .load_canonical_projection(&typed_id, watermark)
        .unwrap();
    assert_eq!(projection.last_sequence, watermark);
    assert_eq!(projection.session.unwrap().id, typed_id);
    assert!(projection.runs.last().unwrap().status.is_terminal());
    send_to_pty(&mut writer, b"q2");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = viewer.try_wait().unwrap() {
            assert!(status.success(), "viewer exited unsuccessfully: {status}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "viewer did not exit: {}",
            parser.screen().contents()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    ureq::post(&format!("http://{endpoint}/daemon/stop"))
        .set("X-Blora-Daemon-Control", &token)
        .send_json(serde_json::json!({"stop_running":false}))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while daemon.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "daemon did not stop");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn send_to_pty(writer: &mut Box<dyn Write + Send>, bytes: &[u8]) {
    writer.write_all(bytes).unwrap();
    writer.flush().unwrap();
}
