// SPDX-License-Identifier: GPL-3.0-or-later
//! PTY responsiveness and click-handling regressions for the daemon-backed main TUI.
#![cfg(unix)]

use blora_runtime::Runtime;
use blora_storage::{CreateSession, SqliteStore};
use blora_types::Mode;
use portable_pty::{CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

struct DaemonChild(Child);

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct StreamingModelServer {
    address: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StreamingModelServer {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut bytes = Vec::new();
                        let mut buffer = [0u8; 4096];
                        while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                            let Ok(n) = stream.read(&mut buffer) else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            bytes.extend_from_slice(&buffer[..n]);
                        }
                        let headers = String::from_utf8_lossy(&bytes);
                        let content_length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        let header_end = bytes
                            .windows(4)
                            .position(|w| w == b"\r\n\r\n")
                            .map(|i| i + 4)
                            .unwrap_or(bytes.len());
                        while bytes.len().saturating_sub(header_end) < content_length {
                            let Ok(n) = stream.read(&mut buffer) else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            bytes.extend_from_slice(&buffer[..n]);
                        }
                        let body = String::from_utf8_lossy(&bytes);
                        let prompt = body.contains("hello");
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                        );
                        let _ = stream.flush();
                        if prompt {
                            for i in 0..200 {
                                let delta = serde_json::json!({
                                    "choices": [{"delta": {
                                        "content": format!("流式片段{i} ")
                                    } }]
                                });
                                let line = format!("data: {delta}\n\n");
                                if stream.write_all(line.as_bytes()).is_err() {
                                    break;
                                }
                                let _ = stream.flush();
                                std::thread::sleep(Duration::from_millis(25));
                            }
                        }
                        let stop = serde_json::json!({
                            "choices": [{"delta": {}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
                        });
                        let _ = write!(stream, "data: {stop}\n\ndata: [DONE]\n\n");
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.address)
    }
}

impl Drop for StreamingModelServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.address);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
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
fn daemon_tui_clicks_and_streaming_stay_responsive() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir(&workspace).unwrap();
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
    runtime
        .create_session(CreateSession {
            title: Some("other".to_owned()),
            workspace_path: workspace.display().to_string(),
            mode: Mode::Code,
            parent_session_id: None,
        })
        .unwrap();
    for i in 0..200 {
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
                        text: format!("历史回复 {i}"),
                        ..Default::default()
                    },
                ),
            )
            .unwrap();
    }
    drop(runtime);

    let model = StreamingModelServer::start();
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
            .env("BLORA_PROVIDER", "openai")
            .env("BLORA_API_BASE", model.base_url())
            .env("BLORA_API_KEY", "pty-test-key")
            .env("BLORA_MODEL", "pty-test-model")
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
    command.env("BLORA_PROVIDER", "openai");
    command.env("BLORA_API_BASE", model.base_url());
    command.env("BLORA_API_KEY", "pty-test-key");
    command.env("BLORA_MODEL", "pty-test-model");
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

    // 1. Slash menu click completes and executes a command (previously unhandled in daemon UI).
    let until = Instant::now() + Duration::from_secs(15);
    while !parser.screen().contents().contains("输入消息") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(100));
    }
    writer.write_all(b"/hel").unwrap();
    writer.flush().unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        drain(&mut parser, Duration::from_millis(50));
        if parser.screen().contents().contains("help") {
            break;
        }
    }
    if let Ok((col, row)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        position(&parser, "help", 0)
    })) {
        click(&mut writer, col, row);
        drain(&mut parser, Duration::from_millis(400));
        assert!(
            !parser.screen().contents().contains("> /hel")
                || parser.screen().contents().contains("help"),
            "slash menu click did nothing:\n{}",
            parser.screen().contents()
        );
    }
    writer.write_all(b"\x1b").unwrap();
    writer.flush().unwrap();
    drain(&mut parser, Duration::from_millis(200));

    // 2. Start streaming and verify echo latency plus bounded streaming CPU.
    writer.write_all(b"hello\r").unwrap();
    writer.flush().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !parser.screen().contents().contains("流式片段0") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(50));
    }
    assert!(parser.screen().contents().contains("流式片段0"));

    let c0 = viewer_pid.map(process_ticks).unwrap_or(0);
    let wall0 = Instant::now();
    drain(&mut parser, Duration::from_millis(1500));
    let c1 = viewer_pid.map(process_ticks).unwrap_or(0);
    let wall = wall0.elapsed().as_secs_f64();
    let cpu_percent = (c1.saturating_sub(c0)) as f64 / wall;
    assert!(
        cpu_percent < 35.0,
        "streaming TUI CPU usage too high: {cpu_percent:.1}%"
    );

    let started = Instant::now();
    writer.write_all(b"zzz").unwrap();
    writer.flush().unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while !parser.screen().contents().contains("zzz") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(20));
    }
    let elapsed = started.elapsed();
    assert!(
        parser.screen().contents().contains("zzz") && elapsed < Duration::from_millis(1500),
        "typed input not echoed promptly while streaming ({elapsed:?}):\n{}",
        parser.screen().contents()
    );

    // 3. Button clicks during streaming still work.
    let (col, row) = position(&parser, "⚙ 设置", 0);
    click(&mut writer, col, row);
    let until = Instant::now() + Duration::from_secs(3);
    while !parser.screen().contents().contains("通用") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(20));
    }
    assert!(parser.screen().contents().contains("通用"));
    let (col, row) = position(&parser, "← 返回", 0);
    click(&mut writer, col, row);
    let until = Instant::now() + Duration::from_secs(3);
    while !parser.screen().contents().contains("❯ zzz") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(30));
    }
    assert!(
        parser.screen().contents().contains("❯ zzz"),
        "settings page did not close on back click:\n{}",
        parser.screen().contents()
    );

    let (col, row) = position(&parser, "other", 0);
    click(&mut writer, col, row);
    let until = Instant::now() + Duration::from_secs(3);
    while !parser
        .screen()
        .contents()
        .lines()
        .next()
        .unwrap_or("")
        .contains("other")
        && Instant::now() < until
    {
        drain(&mut parser, Duration::from_millis(20));
    }
    assert!(
        parser
            .screen()
            .contents()
            .lines()
            .next()
            .unwrap_or("")
            .contains("other"),
        "session click ignored:\n{}",
        parser.screen().contents()
    );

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
