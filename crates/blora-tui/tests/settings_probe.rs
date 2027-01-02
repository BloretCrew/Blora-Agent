// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(unix)]
//! Temporary probe: time opening the settings page in the daemon TUI.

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

fn position(parser: &vt100::Parser, text: &str, nth: usize) -> (u16, u16) {
    let screen = parser.screen();
    let (rows, cols) = screen.size();
    let mut seen = 0usize;
    for row in 0..rows {
        for col in 0..cols {
            if screen
                .contents_between(row, col, row, cols)
                .starts_with(text)
            {
                if seen == nth {
                    return (col, row);
                }
                seen += 1;
            }
        }
    }
    panic!("missing click target {text} #{nth}:\n{}", screen.contents());
}

fn click(writer: &mut Box<dyn Write + Send>, col: u16, row: u16) {
    let escape = format!(
        "\x1b[<0;{};{}M\x1b[<0;{};{}m",
        col + 1,
        row + 1,
        col + 1,
        row + 1
    );
    writer.write_all(escape.as_bytes()).unwrap();
    writer.flush().unwrap();
}

fn process_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let close = stat.rfind(')').unwrap_or(0);
    let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0)
        + fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0)
}

#[test]
fn probe_settings_open_latency() {
    let root = tempfile::tempdir().unwrap();
    let external = std::env::var("BLORA_PROBE_HOME")
        .ok()
        .map(std::path::PathBuf::from);
    let home = external.clone().unwrap_or_else(|| root.path().join("home"));
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    if external.is_none() {
        std::fs::create_dir_all(&home).unwrap();
    }
    if external.is_none() {
        let runtime = Runtime::new(SqliteStore::open(home.join("state.sqlite")).unwrap());
        runtime.complete_tui_onboarding(1).unwrap();
        let sid = runtime
            .create_session(CreateSession {
                title: Some("perf".to_owned()),
                workspace_path: workspace.display().to_string(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        for i in 0..400 {
            runtime
                .append_event(
                    &sid,
                    None,
                    blora_events::KnownPayload::UserInput(blora_events::UserInput {
                        text: format!("历史消息 {i}"),
                        ..Default::default()
                    }),
                )
                .unwrap();
            runtime
                .append_event(
                    &sid,
                    None,
                    blora_events::KnownPayload::AssistantMessageCompleted(
                        blora_events::AssistantMessageCompleted {
                            text: format!("历史回复 {i} 这是一段比较长的内容用于测试渲染性能"),
                            ..Default::default()
                        },
                    ),
                )
                .unwrap();
        }
        for i in 0..100 {
            runtime
                .create_session(CreateSession {
                    title: Some(format!("session {i}")),
                    workspace_path: workspace.display().to_string(),
                    mode: Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
        }
        drop(runtime);
    }

    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .join("blora");
    let daemon = DaemonChild(
        Command::new(&binary)
            .arg("--home")
            .arg(&home)
            .arg("--workspace")
            .arg(&workspace)
            .args(["daemon", "start", "--bind", "127.0.0.1:0"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let discovery = home.join("daemon.json");
    let deadline = Instant::now() + Duration::from_secs(15);
    while !discovery.is_file() {
        assert!(
            Instant::now() < deadline,
            "daemon did not publish discovery"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 140,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(&binary);
    command.arg("--home");
    command.arg(&home);
    command.arg("--workspace");
    command.arg(&workspace);
    command.env("TERM", "xterm-256color");
    command.env("BLORA_LOCALE", "zh-CN");
    command.env("BLORA_IMAGE_PROTOCOL", "off");
    let mut viewer = pair.slave.spawn_command(command).unwrap();
    let viewer_pid = viewer.process_id();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 65536];
        while let Ok(size) = reader.read(&mut buffer) {
            if size == 0 || tx.send(buffer[..size].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut parser = vt100::Parser::new(40, 140, 0);
    let drain = |parser: &mut vt100::Parser, duration: Duration| {
        let until = Instant::now() + duration;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(bytes) => parser.process(&bytes),
                Err(_) => break,
            }
        }
    };

    let until = Instant::now() + Duration::from_secs(15);
    while !parser.screen().contents().contains("输入消息") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(100));
    }
    drain(&mut parser, Duration::from_millis(500));
    let (col, row) = position(&parser, "⚙ 设置", 0);
    let c0 = viewer_pid.map(process_ticks).unwrap_or(0);
    let started = Instant::now();
    click(&mut writer, col, row);
    let mut first_seen = None;
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        drain(&mut parser, Duration::from_millis(20));
        if first_seen.is_none() && parser.screen().contents().contains("通用") {
            first_seen = Some(started.elapsed());
            break;
        }
    }
    let c1 = viewer_pid.map(process_ticks).unwrap_or(0);
    let wall = started.elapsed().as_secs_f64();
    // Sample CPU for 3s after opening.
    let c2 = viewer_pid.map(process_ticks).unwrap_or(0);
    let t2 = Instant::now();
    drain(&mut parser, Duration::from_millis(3000));
    let c3 = viewer_pid.map(process_ticks).unwrap_or(0);
    let wall2 = t2.elapsed().as_secs_f64();
    println!(
        "first_seen={first_seen:?} wall_to_seen={wall:.3}s cpu_during={:.1}% cpu_after={:.1}%",
        (c1.saturating_sub(c0)) as f64 / wall.max(0.001),
        (c3.saturating_sub(c2)) as f64 / wall2.max(0.001)
    );
    println!("screen:\n{}", parser.screen().contents());

    let _ = viewer.kill();
    let _ = viewer.wait();
    let token = std::fs::read_to_string(home.join("daemon.control")).unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&discovery).unwrap()).unwrap();
    let endpoint = record["endpoint"].as_str().unwrap();
    let _ = ureq::post(&format!("http://{endpoint}/daemon/stop"))
        .set("X-Blora-Daemon-Control", &token)
        .send_json(serde_json::json!({"stop_running": false}));
    drop(daemon);
}
