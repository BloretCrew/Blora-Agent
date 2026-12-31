// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end PTY coverage for terminal video posters, external playback,
//! Kitty frame streaming, and GIF animation.
#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize};
use std::{
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

struct ModelServer {
    address: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ModelServer {
    fn start(reply: String) -> Self {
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
                        captured.lock().unwrap().push(body);
                        let event = text_completion(&reply);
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

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).unwrap();
}

fn write_png(path: &Path) {
    let image = image::RgbaImage::from_pixel(320, 180, image::Rgba([40, 120, 210, 255]));
    image::DynamicImage::ImageRgba8(image).save(path).unwrap();
}

fn write_gif(path: &Path) {
    let mut bytes = Vec::new();
    {
        let mut encoder =
            image::codecs::gif::GifEncoder::new_with_speed(std::io::Cursor::new(&mut bytes), 10);
        let frames = [
            image::Rgba([220, 40, 40, 255]),
            image::Rgba([40, 200, 90, 255]),
        ]
        .into_iter()
        .map(|color| {
            image::Frame::from_parts(
                image::RgbaImage::from_pixel(64, 32, color),
                0,
                0,
                image::Delay::from_numer_denom_ms(80, 1),
            )
        });
        encoder.encode_frames(frames).unwrap();
    }
    std::fs::write(path, &bytes).unwrap();
}

struct ChildGuard(Box<dyn portable_pty::Child + Send + Sync>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Harness {
    _root: tempfile::TempDir,
    project: PathBuf,
    marker: PathBuf,
    _guard: ChildGuard,
    writer: Box<dyn Write + Send>,
    output: mpsc::Receiver<Vec<u8>>,
    parser: vt100::Parser,
    raw: String,
    model: ModelServer,
}

impl Harness {
    fn start(protocol: &str, inline_video: &str, reply: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.path().join("home").join("config")).unwrap();
        std::fs::write(project.join("demo.mp4"), b"not a real video").unwrap();
        write_gif(&project.join("anim.gif"));
        let poster = root.path().join("poster.png");
        write_png(&poster);

        let ffprobe = root.path().join("ffprobe");
        write_script(
            &ffprobe,
            r#"printf '%s' '{"streams":[{"width":320,"height":180,"duration":"3.0","r_frame_rate":"10/1"}]}'"#,
        );
        let ffmpeg = root.path().join("ffmpeg");
        write_script(
            &ffmpeg,
            &format!(
                r#"raw=0
size=""
for arg in "$@"; do
  case "$arg" in
    *rawvideo*) raw=1 ;;
    *scale=*) size="${{arg##*scale=}}" ;;
  esac
done
if [ "$raw" = "1" ]; then
  w="${{size%%:*}}"
  h="${{size#*:}}"
  n=$((w*h*4))
  i=0
  while [ "$i" -lt 24 ]; do
    dd if=/dev/zero bs="$n" count=1 2>/dev/null
    sleep 0.06
    i=$((i+1))
  done
else
  cat '{}'
fi"#,
                poster.display()
            ),
        );
        let marker = root.path().join("opened.txt");
        let open_cmd = root.path().join("open.sh");
        write_script(
            &open_cmd,
            &format!("printf '%s' \"$1\" > '{}'", marker.display()),
        );

        let model = ModelServer::start(reply.to_owned());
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
        command.env("BLORA_IMAGE_PROTOCOL", protocol);
        command.env("BLORA_INLINE_VIDEO", inline_video);
        command.env("BLORA_FFPROBE", &ffprobe);
        command.env("BLORA_FFMPEG", &ffmpeg);
        command.env("BLORA_OPEN_CMD", &open_cmd);
        command.env("BLORA_PROVIDER", "openai");
        command.env("BLORA_API_BASE", model.base_url());
        command.env("BLORA_API_KEY", "pty-test-key");
        command.env("BLORA_MODEL", "pty-test-model");

        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let guard = ChildGuard(child);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 65536];
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 || tx.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let mut harness = Self {
            _root: root,
            project,
            marker,
            _guard: guard,
            writer,
            output,
            parser: vt100::Parser::new(40, 140, 0),
            raw: String::new(),
            model,
        };
        harness.wait_text("输入消息", Duration::from_secs(15));
        harness
    }

    fn drain(&mut self, duration: Duration) {
        let until = Instant::now() + duration;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match self.output.recv_timeout(left) {
                Ok(bytes) => {
                    self.raw.push_str(&String::from_utf8_lossy(&bytes));
                    self.parser.process(&bytes);
                }
                Err(_) => break,
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
        self.writer.flush().unwrap();
    }

    fn wait_for(&mut self, mut predicate: impl FnMut(&Self) -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.drain(Duration::from_millis(60));
            if predicate(self) {
                return true;
            }
        }
        false
    }

    fn wait_text(&mut self, needle: &str, timeout: Duration) -> bool {
        self.wait_for(
            |harness| harness.parser.screen().contents().contains(needle),
            timeout,
        )
    }

    fn screen(&self) -> String {
        self.parser.screen().contents()
    }

    fn caption_position(&self, caption: &str) -> Option<(u16, u16)> {
        let contents = self.screen();
        let lines: Vec<&str> = contents.lines().collect();
        for (row_index, line) in lines.iter().enumerate() {
            if let Some(byte_index) = line.find(caption) {
                let display_col = line[..byte_index].width();
                // Click on the poster row immediately above the caption.
                let x = (display_col + 3) as u16;
                let y = row_index as u16;
                return Some((x, y));
            }
        }
        None
    }

    fn paste_and_submit(&mut self, path: &Path) {
        let paste = format!("\x1b[200~{}\x1b[201~", path.display());
        self.send(paste.as_bytes());
        self.drain(Duration::from_millis(400));
        self.send(b"\r");
    }

    fn attachment_files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let root = self.project.join(".blora").join("attachments");
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files
    }
}

#[test]
fn pty_child_main() {
    if std::env::var("PTY_CHILD_MODE").ok().as_deref() != Some("1") {
        return;
    }
    let home = PathBuf::from(std::env::var("PTY_CHILD_HOME").unwrap());
    let workspace = PathBuf::from(std::env::var("PTY_CHILD_WORKSPACE").unwrap());
    std::fs::create_dir_all(&home).unwrap();
    let store = blora_storage::SqliteStore::open(home.join("state.sqlite")).unwrap();
    let runtime = blora_runtime::Runtime::new(store);
    runtime.complete_tui_onboarding(1).unwrap();
    blora_tui::run(&runtime, &workspace).unwrap();
    std::process::exit(0);
}

#[test]
fn pasted_video_attachment_renders_poster_and_click_opens_external_player() {
    let mut harness = Harness::start("unicode", "poster", "收到视频，测试完成");
    let video = harness.project.join("demo.mp4");
    harness.paste_and_submit(&video);
    assert!(
        harness.wait_for(
            |harness| {
                harness.screen().contains("▶ demo.mp4")
                    && harness.screen().contains("收到视频，测试完成")
            },
            Duration::from_secs(15)
        ),
        "video poster caption did not render:\n{}",
        harness.screen()
    );
    assert!(
        harness
            .attachment_files()
            .iter()
            .any(|path| path.extension().and_then(|ext| ext.to_str()) == Some("mp4")),
        "pasted video path should be stored as an attachment"
    );
    harness.drain(Duration::from_millis(300));
    let (x, y) = harness
        .caption_position("▶ demo.mp4")
        .expect("caption row should be visible");
    assert!(
        !harness.model.requests.lock().unwrap().is_empty(),
        "submitting a pasted video should reach the model"
    );
    harness.send(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
    assert!(
        harness.wait_for(
            |harness| harness.marker.exists()
                && std::fs::read_to_string(&harness.marker)
                    .unwrap_or_default()
                    .ends_with(".mp4"),
            Duration::from_secs(5)
        ),
        "clicking a video poster should launch the external player:\n{}",
        harness.screen()
    );
    assert!(
        harness.wait_for(
            |harness| harness.screen().contains("正在打开视频：demo.mp4")
                || harness.screen().contains("正在打开视频"),
            Duration::from_secs(5)
        ),
        "expected the open status message:\n{}",
        harness.screen()
    );
}

#[test]
fn video_mode_off_falls_back_to_text_without_kitty_output() {
    let mut harness = Harness::start("kitty", "off", "视频如下：\n\n[演示](demo.mp4)");
    harness.send("显示视频\r".as_bytes());
    assert!(
        harness.wait_for(
            |harness| harness.screen().contains("[视频: 演示 · 0:03 · 320x180]"),
            Duration::from_secs(15)
        ),
        "video off mode should render a text fallback:\n{}",
        harness.screen()
    );
    assert!(
        harness.screen().contains("[视频: 演示 · 0:03 · 320x180]"),
        "fallback text should include video name and metadata:\n{}",
        harness.screen()
    );
    assert!(
        !harness.raw.contains("\x1b_G"),
        "video off mode must not emit Kitty graphics sequences"
    );
    assert!(!harness.screen().contains('\u{10eeee}'));
}

#[test]
fn kitty_video_playback_streams_frames_and_esc_stops() {
    let mut harness = Harness::start("kitty", "play", "视频如下：\n\n[演示](demo.mp4)");
    harness.send("显示视频\r".as_bytes());
    assert!(
        harness.wait_for(
            |harness| harness.screen().contains("▶ 演示"),
            Duration::from_secs(15)
        ),
        "video poster caption did not render:\n{}",
        harness.screen()
    );
    assert!(
        harness.raw.contains("\x1b_Ga=T,U=1,"),
        "poster should be transmitted through Kitty virtual placements"
    );
    let image_id = harness
        .raw
        .split("\x1b_Ga=T,U=1,")
        .nth(1)
        .and_then(|rest| rest.split(',').find_map(|part| part.strip_prefix("i=")))
        .and_then(|value| value.split(';').next())
        .and_then(|value| value.parse::<u32>().ok())
        .expect("poster transmit should include an image id");
    let (x, y) = harness
        .caption_position("▶ 演示")
        .expect("caption row should be visible");
    harness.send(format!("\x1b[<35;{x};{y}M").as_bytes());
    harness.drain(Duration::from_millis(500));
    let before = harness
        .raw
        .matches(&format!("a=T,U=1,i={image_id}"))
        .count();
    harness.send(b"\r");
    assert!(
        harness.wait_for(
            |harness| {
                harness
                    .raw
                    .matches(&format!("a=T,U=1,i={image_id}"))
                    .count()
                    >= before + 2
            },
            Duration::from_secs(10)
        ),
        "embedded playback should stream frames with the same image id:\n{}",
        harness.screen()
    );
    assert!(
        !harness.marker.exists(),
        "embedded playback should not launch the external player"
    );
    harness.send(b"\x1b");
    assert!(
        harness.wait_for(
            |harness| harness.screen().contains("已停止视频播放"),
            Duration::from_secs(5)
        ),
        "Esc should stop playback:\n{}",
        harness.screen()
    );
}

#[test]
fn gif_attachment_animates_through_kitty_frames() {
    let mut harness = Harness::start("kitty", "poster", "动图如下：\n\n![动图](anim.gif)");
    harness.send("显示动图\r".as_bytes());
    assert!(
        harness.wait_for(
            |harness| harness.raw.contains("\x1b_Ga=T,U=1,"),
            Duration::from_secs(15)
        ),
        "GIF poster should be transmitted through Kitty"
    );
    let image_id = harness
        .raw
        .split("\x1b_Ga=T,U=1,")
        .nth(1)
        .and_then(|rest| rest.split(',').find_map(|part| part.strip_prefix("i=")))
        .and_then(|value| value.split(';').next())
        .and_then(|value| value.parse::<u32>().ok())
        .expect("GIF poster transmit should include an image id");
    let before = harness
        .raw
        .matches(&format!("a=T,U=1,i={image_id}"))
        .count();
    assert!(
        harness.wait_for(
            |harness| {
                harness
                    .raw
                    .matches(&format!("a=T,U=1,i={image_id}"))
                    .count()
                    >= before + 2
            },
            Duration::from_secs(5)
        ),
        "GIF playback should keep streaming frames with the same image id"
    );
}
