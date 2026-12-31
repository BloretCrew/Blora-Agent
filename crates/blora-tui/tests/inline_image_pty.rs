// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end PTY coverage for terminal inline images and pasted image attachments.
//!
//! Spawns the current test binary as a PTY child that calls `blora_tui::run`,
//! so the tests run without requiring the `blora` CLI binary to be built.
#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize};
use std::{
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

struct ModelServer {
    address: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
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
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let body = read_http_request(&mut stream).unwrap_or_default();
                        captured.lock().unwrap().push(body.clone());
                        let event = text_completion("收到图片，测试完成");
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{event}",
                            event.len()
                        );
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
            requests,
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

fn read_http_request(stream: &mut std::net::TcpStream) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
        let size = stream.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..size]);
    }
    let headers = String::from_utf8_lossy(&bytes).into_owned();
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
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
        .unwrap_or(bytes.len());
    while bytes.len().saturating_sub(header_end) < content_length {
        let size = stream.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..size]);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn text_completion(text: &str) -> String {
    format!(
        "data: {{\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"test\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{}}}}}]}}\n\ndata: {{\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"test\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n",
        serde_json::Value::String(text.to_owned())
    )
}

fn write_png(path: &std::path::Path, width: u32, height: u32) {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba([220, 90, 40, 255]));
    image::DynamicImage::ImageRgba8(image).save(path).unwrap();
}

struct ChildGuard(Box<dyn portable_pty::Child + Send + Sync>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct SessionResult {
    raw: String,
    screen: String,
    requests: Vec<String>,
}

fn run_session(image_protocol: &str) -> SessionResult {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(root.path().join("home").join("config")).unwrap();
    write_png(&project.join("cat.png"), 80, 40);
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
    command.env("TERM", "xterm-kitty");
    command.env("TERM_PROGRAM", "kitty");
    command.env("KITTY_WINDOW_ID", "1");
    command.env("BLORA_IMAGE_PROTOCOL", image_protocol);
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
    let mut raw = String::new();
    let mut parser = vt100::Parser::new(40, 140, 0);
    let drain = |parser: &mut vt100::Parser, raw: &mut String, duration: Duration| {
        let until = Instant::now() + duration;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match output.recv_timeout(left) {
                Ok(bytes) => {
                    raw.push_str(&String::from_utf8_lossy(&bytes));
                    parser.process(&bytes);
                }
                Err(_) => break,
            }
        }
    };
    let until = Instant::now() + Duration::from_secs(15);
    while !parser.screen().contents().contains("输入消息") && Instant::now() < until {
        drain(&mut parser, &mut raw, Duration::from_millis(100));
    }
    assert!(
        parser.screen().contents().contains("输入消息"),
        "TUI did not start:\n{}",
        parser.screen().contents()
    );

    let png_path = project.join("cat.png");
    let paste = format!("\x1b[200~{}\x1b[201~", png_path.display());
    writer.write_all(paste.as_bytes()).unwrap();
    writer.flush().unwrap();
    drain(&mut parser, &mut raw, Duration::from_millis(500));
    writer.write_all(b"\r").unwrap();
    writer.flush().unwrap();

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        drain(&mut parser, &mut raw, Duration::from_millis(100));
        if model
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|body| body.contains("image"))
            && parser.screen().contents().contains("收到图片")
        {
            break;
        }
    }
    drain(&mut parser, &mut raw, Duration::from_millis(400));
    SessionResult {
        raw,
        screen: parser.screen().contents(),
        requests: model.requests.lock().unwrap().clone(),
    }
}

#[test]
fn pty_child_main() {
    if std::env::var("PTY_CHILD_MODE").ok().as_deref() != Some("1") {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var("PTY_CHILD_HOME").unwrap());
    let workspace = std::path::PathBuf::from(std::env::var("PTY_CHILD_WORKSPACE").unwrap());
    std::fs::create_dir_all(&home).unwrap();
    let store = blora_storage::SqliteStore::open(&home.join("state.sqlite")).unwrap();
    let runtime = blora_runtime::Runtime::new(store);
    runtime.complete_tui_onboarding(1).unwrap();
    blora_tui::run(&runtime, &workspace).unwrap();
    std::process::exit(0);
}

#[test]
fn pasted_image_attachment_reaches_model_in_unicode_mode() {
    let result = run_session("unicode");
    assert!(
        result
            .requests
            .iter()
            .any(|body| body.contains("image_url") || body.contains("image/png")),
        "expected image content in model request, got {} requests; screen:\n{}",
        result.requests.len(),
        result.screen
    );
    assert!(
        result.screen.contains("收到图片") || result.raw.contains("收到图片"),
        "screen should show scripted reply:\n{}",
        result.screen
    );
}

#[test]
fn kitty_mode_sends_virtual_transmit_and_placeholders_after_paste() {
    let result = run_session("kitty");
    assert!(
        result.raw.contains("\x1b_Ga=T,U=1,"),
        "kitty virtual transmit must be written to the tty"
    );
    assert!(
        result.raw.contains('\u{10eeee}'),
        "kitty unicode placeholder cells must be painted"
    );
}

#[test]
fn protocol_off_falls_back_to_text_without_kitty_output() {
    let result = run_session("off");
    assert!(
        !result.raw.contains("\x1b_G"),
        "protocol off must not emit Kitty APC sequences"
    );
    assert!(!result.screen.contains('\u{10eeee}'));
}
