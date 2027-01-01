// SPDX-License-Identifier: GPL-3.0-or-later
//! Temporary PTY responsiveness probe while an agent run is streaming.
#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize};
use std::{
    io::{Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

struct ModelServer {
    address: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ModelServer {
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
                            for i in 0..120 {
                                let delta = serde_json::json!({
                                    "choices": [{"delta": {
                                        "reasoning_content": format!("思考片段{i} "),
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

impl Drop for ModelServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.address);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct ChildGuard(Box<dyn portable_pty::Child + Send + Sync>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn typing_stays_responsive_while_agent_streams() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(root.path().join("home").join("config")).unwrap();
    let model = ModelServer::start();

    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 140,
            pixel_width: 1120,
            pixel_height: 640,
        })
        .unwrap();
    let mut command = CommandBuilder::new(std::env::current_exe().unwrap());
    command.arg("--exact");
    command.arg("pty_child_main");
    command.arg("--nocapture");
    command.arg("--test-threads=1");
    command.env("PTY_CHILD_MODE", "1");
    command.env("PTY_CHILD_HOME", root.path().join("home"));
    command.env("PTY_CHILD_WORKSPACE", &project);
    command.env("HOME", root.path().join("home"));
    command.env("XDG_CONFIG_HOME", root.path().join("home").join("config"));
    command.env("BLORA_HOME", root.path().join("home"));
    command.env("BLORA_LOCALE", "zh-CN");
    command.env("BLORA_TRANSLATION_BASE_URL", "http://127.0.0.1:1");
    command.env("TERM", "xterm-256color");
    command.env("BLORA_IMAGE_PROTOCOL", "off");
    command.env("BLORA_PROVIDER", "openai");
    command.env("BLORA_API_BASE", model.base_url());
    command.env("BLORA_API_KEY", "pty-test-key");
    command.env("BLORA_MODEL", "pty-test-model");

    let child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let _guard = ChildGuard(child);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (tx, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 65536];
        while let Ok(n) = reader.read(&mut buffer) {
            if n == 0 || tx.send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut parser = vt100::Parser::new(40, 140, 0);
    let drain = |parser: &mut vt100::Parser, duration: Duration| {
        let until = Instant::now() + duration;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match output.recv_timeout(left) {
                Ok(bytes) => parser.process(&bytes),
                Err(_) => break,
            }
        }
    };
    let until = Instant::now() + Duration::from_secs(15);
    while !parser.screen().contents().contains("输入消息") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(100));
    }
    assert!(parser.screen().contents().contains("输入消息"));
    let until = Instant::now() + Duration::from_secs(10);
    while !parser.screen().contents().contains("历史回复 119") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(50));
    }
    assert!(
        parser.screen().contents().contains("历史回复 119"),
        "seeded history not selected:\n{}",
        parser.screen().contents()
    );
    writer.write_all(b"hello\r").unwrap();
    writer.flush().unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !parser.screen().contents().contains("流式片段0") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(50));
    }
    assert!(
        parser.screen().contents().contains("流式片段0"),
        "stream did not start:\n{}",
        parser.screen().contents()
    );

    let started = Instant::now();
    writer.write_all(b"zzz").unwrap();
    writer.flush().unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while !parser.screen().contents().contains("zzz") && Instant::now() < until {
        drain(&mut parser, Duration::from_millis(30));
    }
    let elapsed = started.elapsed();
    assert!(
        parser.screen().contents().contains("zzz"),
        "typed input not echoed within 2s while streaming (elapsed {:?}):\n{}",
        elapsed,
        parser.screen().contents()
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "typed input echo took too long while streaming: {:?}",
        elapsed
    );
}

#[test]
fn pty_child_main() {
    if std::env::var("PTY_CHILD_MODE").ok().as_deref() != Some("1") {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var("PTY_CHILD_HOME").unwrap());
    let workspace = std::path::PathBuf::from(std::env::var("PTY_CHILD_WORKSPACE").unwrap());
    std::fs::create_dir_all(&home).unwrap();
    let store = blora_storage::SqliteStore::open(home.join("state.sqlite")).unwrap();
    let runtime = blora_runtime::Runtime::new(store);
    runtime.complete_tui_onboarding(1).unwrap();
    let sid = runtime
        .create_session(blora_storage::CreateSession {
            title: Some("seeded".to_owned()),
            workspace_path: workspace.display().to_string(),
            mode: blora_types::Mode::Code,
            parent_session_id: None,
        })
        .unwrap();
    for i in 0..120 {
        runtime
            .append_event(
                &sid,
                None,
                blora_events::KnownPayload::UserInput(blora_events::UserInput {
                    text: format!(
                        "<group-timeline>\n[2027-01-01 14:49:03] 小明 (openid: u{i}, role: member): 这是一个很长很长的历史消息内容用来模拟真实群聊上下文 {i} [message_id: m{i}]\n</group-timeline>\n\n消息 {i}"
                    ),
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
    blora_tui::run(&runtime, &workspace).unwrap();
    std::process::exit(0);
}
