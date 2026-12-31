// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Video and GIF media support for the terminal transcript: bounded ffprobe /
//! ffmpeg wrappers, poster caching, external playback, Kitty frame streaming,
//! and GIF animation.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use blora_content::AttachmentRef;
use image::AnimationDecoder as _;
use image::RgbaImage;

use crate::terminal_image::{self, ImageProtocol, RenderedImage};

const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mov", "mkv", "avi", "m4v"];
const INFO_CACHE_MAX: usize = 64;
const POSTER_CACHE_MAX: usize = 32;
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const POSTER_TIMEOUT: Duration = Duration::from_secs(3);
const POSTER_MAX_BYTES: usize = 4 * 1024 * 1024;
const PROBE_MAX_BYTES: usize = 64 * 1024;
const VIDEO_PLAYBACK_FPS: u32 = 8;
const VIDEO_MAX_WIDTH: u32 = 320;
const VIDEO_MAX_HEIGHT: u32 = 240;
const MAX_GIF_FRAMES: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineVideoMode {
    Poster,
    Play,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    pub fps_x100: u32,
}

impl VideoInfo {
    pub(crate) fn duration_label(&self) -> String {
        format_duration(self.duration_ms)
    }

    pub(crate) fn resolution_label(&self) -> String {
        if self.width > 0 && self.height > 0 {
            format!("{}x{}", self.width, self.height)
        } else {
            String::new()
        }
    }
}

pub(crate) fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            VIDEO_EXTENSIONS
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

pub(crate) fn video_mime_for_path(path: &Path) -> Option<&'static str> {
    let extension = path.extension().and_then(|value| value.to_str())?;
    match extension.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        "mkv" => Some("video/x-matroska"),
        "avi" => Some("video/x-msvideo"),
        _ => None,
    }
}

pub(crate) fn is_video_attachment(attachment: &AttachmentRef) -> bool {
    attachment.kind == "video"
        || attachment.mime.to_ascii_lowercase().starts_with("video/")
        || is_video_path(Path::new(&attachment.path))
}

pub(crate) fn is_gif_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("gif"))
}

pub(crate) fn format_duration(duration_ms: u64) -> String {
    let total_seconds = duration_ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub(crate) fn video_info_label(info: &VideoInfo) -> String {
    let mut parts = Vec::new();
    if info.duration_ms > 0 {
        parts.push(info.duration_label());
    }
    let resolution = info.resolution_label();
    if !resolution.is_empty() {
        parts.push(resolution);
    }
    parts.join(" · ")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FileKey {
    path: String,
    modified_ns: u128,
    len: u64,
}

fn file_key(path: &Path) -> Option<FileKey> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    Some(FileKey {
        path: path.to_string_lossy().into_owned(),
        modified_ns,
        len: metadata.len(),
    })
}

struct InfoCache {
    entries: HashMap<FileKey, Option<VideoInfo>>,
    order: Vec<FileKey>,
}

impl InfoCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
        }
    }

    fn get(&mut self, key: &FileKey) -> Option<Option<VideoInfo>> {
        let value = self.entries.get(key).cloned()?;
        self.order.retain(|item| item != key);
        self.order.push(key.clone());
        Some(value)
    }

    fn insert(&mut self, key: FileKey, value: Option<VideoInfo>) {
        self.entries.insert(key.clone(), value);
        self.order.push(key);
        while self.order.len() > INFO_CACHE_MAX {
            let oldest = self.order.remove(0);
            self.entries.remove(&oldest);
        }
    }
}

fn info_cache() -> &'static Mutex<InfoCache> {
    static CACHE: OnceLock<Mutex<InfoCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(InfoCache::new()))
}

#[cfg(test)]
static TEST_TOOLS: Mutex<Option<(Option<String>, Option<String>)>> = Mutex::new(None);
#[cfg(test)]
static TEST_OPEN_CMD: Mutex<Option<String>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_test_open_cmd(command: Option<String>) {
    *TEST_OPEN_CMD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = command;
}

#[cfg(test)]
pub(crate) fn set_test_tools(ffmpeg: Option<String>, ffprobe: Option<String>) {
    *TEST_TOOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((ffmpeg, ffprobe));
}

#[cfg(test)]
pub(crate) fn clear_test_tools() {
    *TEST_TOOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

#[cfg(test)]
fn test_tool(ffmpeg: bool) -> Option<String> {
    TEST_TOOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|(ffmpeg_program, ffprobe_program)| {
            if ffmpeg {
                ffmpeg_program.clone()
            } else {
                ffprobe_program.clone()
            }
        })
}

fn ffprobe_program() -> String {
    #[cfg(test)]
    if let Some(program) = test_tool(false) {
        return program;
    }
    resolve_program("BLORA_FFPROBE", "ffprobe")
}

pub(crate) fn ffmpeg_program() -> String {
    #[cfg(test)]
    if let Some(program) = test_tool(true) {
        return program;
    }
    resolve_program("BLORA_FFMPEG", "ffmpeg")
}

fn resolve_program(env_key: &str, name: &str) -> String {
    if let Ok(value) = std::env::var(env_key) {
        let value = value.trim();
        if !value.is_empty() {
            return value.to_owned();
        }
    }
    if let Some(path) = fallback_program_path(name) {
        return path;
    }
    name.to_owned()
}

fn fallback_program_path(name: &str) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join(".local/bin").join(name));
        candidates.push(home.join("bin").join(name));
    }
    candidates.push(PathBuf::from("/usr/local/bin").join(name));
    candidates.push(PathBuf::from("/usr/bin").join(name));
    candidates.push(PathBuf::from("/opt/homebrew/bin").join(name));
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned())
}

/// Probe video metadata with caching. Returns `None` when ffprobe is missing
/// or the file cannot be read.
pub(crate) fn probe_cached(path: &Path) -> Option<VideoInfo> {
    let key = file_key(path)?;
    if let Some(hit) = info_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return hit;
    }
    let value = probe_with(path, &ffprobe_program());
    info_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, value.clone());
    value
}

pub(crate) fn probe_with(path: &Path, program: &str) -> Option<VideoInfo> {
    let mut command = Command::new(program);
    command
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,duration,r_frame_rate:format=duration",
            "-of",
            "json",
        ])
        .arg(path);
    let output = run_command_with_timeout(command, PROBE_TIMEOUT, PROBE_MAX_BYTES)?;
    parse_probe_json(&String::from_utf8_lossy(&output))
}

pub(crate) fn parse_probe_json(text: &str) -> Option<VideoInfo> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let stream = value
        .get("streams")
        .and_then(serde_json::Value::as_array)
        .and_then(|streams| streams.first())?;
    let width = stream
        .get("width")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    let height = stream
        .get("height")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    if width == 0 || height == 0 {
        return None;
    }
    let duration_ms = parse_duration_ms(stream.get("duration"))
        .or_else(|| {
            parse_duration_ms(
                value
                    .get("format")
                    .and_then(|format| format.get("duration")),
            )
        })
        .unwrap_or(0);
    let fps_x100 = stream
        .get("r_frame_rate")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_frame_rate)
        .unwrap_or(0);
    Some(VideoInfo {
        width,
        height,
        duration_ms,
        fps_x100,
    })
}

fn parse_duration_ms(value: Option<&serde_json::Value>) -> Option<u64> {
    let value = value?;
    let seconds = match value {
        serde_json::Value::Number(number) => number.as_f64()?,
        serde_json::Value::String(text) => text.parse::<f64>().ok()?,
        _ => return None,
    };
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some((seconds * 1000.0).round() as u64)
}

fn parse_frame_rate(rate: &str) -> Option<u32> {
    let (numerator, denominator) = rate.split_once('/')?;
    let numerator = numerator.parse::<f64>().ok()?;
    let denominator = denominator.parse::<f64>().ok()?;
    if denominator <= 0.0 || !numerator.is_finite() {
        return None;
    }
    Some((numerator / denominator * 100.0).round() as u32)
}

fn run_command_with_timeout(
    mut command: Command,
    timeout: Duration,
    max_output: usize,
) -> Option<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let overflow = Arc::new(AtomicBool::new(false));
    let overflow_flag = Arc::clone(&overflow);
    let reader = thread::spawn(move || -> Vec<u8> {
        let mut out = Vec::new();
        let mut reader = std::io::BufReader::new(stdout);
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(size) => {
                    if out.len().saturating_add(size) > max_output {
                        overflow_flag.store(true, Ordering::Relaxed);
                        break;
                    }
                    out.extend_from_slice(&buffer[..size]);
                }
            }
        }
        out
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => {
                let _ = child.kill();
                break;
            }
        }
    }
    let output = reader.join().ok()?;
    if overflow.load(Ordering::Relaxed) || output.is_empty() {
        return None;
    }
    Some(output)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PosterKey {
    file: FileKey,
    cols: usize,
    rows: usize,
    protocol: ImageProtocol,
}

struct PosterCache {
    entries: HashMap<PosterKey, Arc<RenderedImage>>,
    order: Vec<PosterKey>,
}

impl PosterCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
        }
    }

    fn get(&mut self, key: &PosterKey) -> Option<Arc<RenderedImage>> {
        let entry = self.entries.get(key).cloned()?;
        self.order.retain(|item| item != key);
        self.order.push(key.clone());
        Some(entry)
    }

    fn insert(&mut self, key: PosterKey, image: Arc<RenderedImage>) {
        self.entries.insert(key.clone(), image);
        self.order.push(key);
        while self.order.len() > POSTER_CACHE_MAX {
            let oldest = self.order.remove(0);
            self.entries.remove(&oldest);
        }
    }
}

fn poster_cache() -> &'static Mutex<PosterCache> {
    static CACHE: OnceLock<Mutex<PosterCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(PosterCache::new()))
}

/// Extract the first frame and render it as a terminal image on an exact cell grid.
pub(crate) fn render_poster(
    path: &Path,
    max_cols: usize,
    max_rows: usize,
    protocol: ImageProtocol,
) -> Option<Arc<RenderedImage>> {
    if protocol == ImageProtocol::Off {
        return None;
    }
    let file = file_key(path)?;
    let info = probe_cached(path)?;
    let (cols, rows) = terminal_image::grid_for(
        info.width,
        info.height,
        max_cols.clamp(1, 160),
        max_rows.clamp(1, 64),
    );
    let key = PosterKey {
        file,
        cols,
        rows,
        protocol,
    };
    if let Some(hit) = poster_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Some(hit);
    }
    let target_w = (cols as u32).saturating_mul(16);
    let target_h = (rows as u32).saturating_mul(32);
    let png = extract_poster_png(path, target_w, target_h)?;
    let image_id = terminal_image::image_id_for(path, info.width, info.height, cols, rows);
    let image = terminal_image::render_png_bytes_exact(&png, cols, rows, protocol, image_id)?;
    let image = Arc::new(image);
    poster_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, Arc::clone(&image));
    Some(image)
}

/// Hover preview always uses truecolor half-blocks for overlay drawing.
pub(crate) fn render_preview_poster(
    path: &Path,
    max_cols: usize,
    max_rows: usize,
) -> Option<Arc<RenderedImage>> {
    render_poster(path, max_cols, max_rows, ImageProtocol::Unicode)
}

pub(crate) fn extract_poster_png(path: &Path, width: u32, height: u32) -> Option<Vec<u8>> {
    extract_poster_png_with(path, width, height, &ffmpeg_program())
}

fn extract_poster_png_with(path: &Path, width: u32, height: u32, program: &str) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let mut command = Command::new(program);
    command
        .args(["-v", "error", "-nostdin", "-ss", "0", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={width}:{height}"),
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "-",
        ]);
    run_command_with_timeout(command, POSTER_TIMEOUT, POSTER_MAX_BYTES)
}

/// Open a video in the user's preferred external player.
pub(crate) fn open_external(path: &Path) -> Result<(), String> {
    #[cfg(test)]
    let configured = TEST_OPEN_CMD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .or_else(|| std::env::var("BLORA_OPEN_CMD").ok());
    #[cfg(not(test))]
    let configured = std::env::var("BLORA_OPEN_CMD").ok();
    if let Some(command) = configured {
        let command = command.trim();
        if !command.is_empty() {
            let mut process = Command::new(command);
            process.arg(path);
            return spawn_detached(process).map_err(|error| format!("无法启动外部播放器：{error}"));
        }
    }
    let candidates: &[(&str, &[&str])] = &[
        ("mpv", &["--force-window=yes"]),
        ("ffplay", &["-autoexit", "-loglevel", "quiet"]),
        ("xdg-open", &[]),
        ("open", &[]),
    ];
    for (program, args) in candidates {
        let mut process = Command::new(program);
        process.args(*args).arg(path);
        if spawn_detached(process).is_ok() {
            return Ok(());
        }
    }
    #[cfg(windows)]
    {
        let mut process = Command::new("cmd");
        process.args(["/C", "start", ""]).arg(path);
        if spawn_detached(process).is_ok() {
            return Ok(());
        }
    }
    Err("未找到可用的视频播放器（mpv / ffplay / xdg-open）".to_owned())
}

fn spawn_detached(mut command: Command) -> std::io::Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

// ── Embedded video playback (Kitty) ─────────────────────────────────────────

fn playback_frame_size(cols: usize, rows: usize) -> (u32, u32) {
    let base_w = (cols.max(1) as f64) * 8.0;
    let base_h = (rows.max(1) as f64) * 16.0;
    let scale = (f64::from(VIDEO_MAX_WIDTH) / base_w)
        .min(f64::from(VIDEO_MAX_HEIGHT) / base_h)
        .clamp(0.05, 1.0);
    let width = (base_w * scale).round().max(2.0) as u32;
    let height = (base_h * scale).round().max(2.0) as u32;
    (width, height)
}

struct VideoDecoder {
    receiver: Receiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    handle: Option<JoinHandle<()>>,
}

impl VideoDecoder {
    fn spawn(path: &Path, width: u32, height: u32) -> Option<Self> {
        let program = ffmpeg_program();
        let mut command = Command::new(program);
        command
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args([
                "-an",
                "-vf",
                &format!("fps={VIDEO_PLAYBACK_FPS},scale={width}:{height}"),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().ok()?;
        let stdout = child.stdout.take()?;
        let child = Arc::new(Mutex::new(Some(child)));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::sync_channel(2);
        let stop_thread = Arc::clone(&stop);
        let frame_size = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if frame_size == 0 {
            return None;
        }
        let handle = thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            let mut frame = vec![0u8; frame_size];
            let interval = Duration::from_millis(1000 / u64::from(VIDEO_PLAYBACK_FPS));
            let mut next_due = Instant::now();
            loop {
                if stop_thread.load(Ordering::Relaxed) {
                    break;
                }
                if reader.read_exact(&mut frame).is_err() {
                    break;
                }
                let now = Instant::now();
                if next_due > now {
                    let mut remaining = next_due - now;
                    while !remaining.is_zero() {
                        if stop_thread.load(Ordering::Relaxed) {
                            return;
                        }
                        let chunk = remaining.min(Duration::from_millis(10));
                        thread::sleep(chunk);
                        remaining = remaining.saturating_sub(chunk);
                    }
                }
                match tx.try_send(frame.clone()) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        // Decoder outran the renderer; keep the newest frame only.
                        let _ = tx.try_send(frame.clone());
                    }
                    Err(TrySendError::Disconnected(_)) => break,
                }
                next_due = Instant::now() + interval;
            }
        });
        Some(Self {
            receiver: rx,
            stop,
            child,
            handle: Some(handle),
        })
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(child) = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            let _ = child.kill();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(mut child) = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = child.wait();
        }
    }
}

pub(crate) struct VideoPlayback {
    pub path: PathBuf,
    pub image_id: u32,
    pub cols: usize,
    pub rows: usize,
    pub poster_transmit: String,
    pub paused: bool,
    frame_w: u32,
    frame_h: u32,
    decoder: Option<VideoDecoder>,
    finished: bool,
}

impl VideoPlayback {
    pub(crate) fn start(
        path: &Path,
        image_id: u32,
        cols: usize,
        rows: usize,
        poster_transmit: String,
    ) -> Option<Self> {
        let (frame_w, frame_h) = playback_frame_size(cols, rows);
        let decoder = VideoDecoder::spawn(path, frame_w, frame_h)?;
        Some(Self {
            path: path.to_path_buf(),
            image_id,
            cols,
            rows,
            poster_transmit,
            paused: false,
            frame_w,
            frame_h,
            decoder: Some(decoder),
            finished: false,
        })
    }

    pub(crate) fn is_playing(&self) -> bool {
        !self.paused && !self.finished && self.decoder.is_some()
    }

    pub(crate) fn toggle_pause(&mut self) {
        if self.paused || self.finished {
            self.paused = false;
            self.finished = false;
            self.decoder = VideoDecoder::spawn(&self.path, self.frame_w, self.frame_h);
            if self.decoder.is_none() {
                self.paused = true;
            }
        } else {
            self.paused = true;
            self.decoder = None;
        }
    }

    pub(crate) fn drain_latest_frame(&mut self) -> Option<Vec<u8>> {
        if self.paused {
            return None;
        }
        let mut latest = None;
        let mut disconnected = false;
        if let Some(decoder) = self.decoder.as_ref() {
            loop {
                match decoder.receiver.try_recv() {
                    Ok(frame) => latest = Some(frame),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected && latest.is_none() {
            self.finished = true;
            self.decoder = None;
        }
        latest
    }

    pub(crate) fn encode_frame(&self, rgba: &[u8]) -> Option<String> {
        let image = RgbaImage::from_raw(self.frame_w, self.frame_h, rgba.to_vec())?;
        terminal_image::encode_rgba_kitty(&image, self.image_id, self.cols, self.rows)
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }
}

// ── GIF animation ───────────────────────────────────────────────────────────

pub(crate) struct GifPlayback {
    frames: Vec<Arc<RenderedImage>>,
    delays: Vec<Duration>,
    index: usize,
    next_at: Instant,
}

impl GifPlayback {
    pub(crate) fn load(
        path: &Path,
        cols: usize,
        rows: usize,
        image_id: u32,
        protocol: ImageProtocol,
    ) -> Option<Self> {
        if protocol == ImageProtocol::Off || cols == 0 || rows == 0 {
            return None;
        }
        let file = std::fs::File::open(path).ok()?;
        let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file)).ok()?;
        let frames = decoder
            .into_frames()
            .take(MAX_GIF_FRAMES)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        if frames.len() <= 1 {
            return None;
        }
        let mut out_frames = Vec::with_capacity(frames.len());
        let mut delays = Vec::with_capacity(frames.len());
        for frame in frames {
            let delay: Duration = frame.delay().into();
            let delay = delay.clamp(Duration::from_millis(20), Duration::from_millis(2000));
            let rgba = frame.into_buffer();
            let rendered =
                terminal_image::render_rgba_frame(&rgba, cols, rows, protocol, image_id)?;
            out_frames.push(Arc::new(rendered));
            delays.push(delay);
        }
        let next_at = Instant::now() + delays[0];
        Some(Self {
            frames: out_frames,
            delays,
            index: 0,
            next_at,
        })
    }

    /// Return the next frame when its delay has elapsed.
    pub(crate) fn poll(&mut self, now: Instant) -> Option<Arc<RenderedImage>> {
        if now < self.next_at || self.frames.is_empty() {
            return None;
        }
        self.index = (self.index + 1) % self.frames.len();
        self.next_at = now + self.delays[self.index];
        Some(Arc::clone(&self.frames[self.index]))
    }

    pub(crate) fn current_frame(&self) -> Option<Arc<RenderedImage>> {
        self.frames.get(self.index).cloned()
    }

    /// Restart the delay for the current frame after a pause or reload.
    pub(crate) fn resume(&mut self, now: Instant) {
        if !self.frames.is_empty() {
            self.next_at = now + self.delays[self.index];
        }
    }

    #[cfg(test)]
    pub(crate) fn frame_count(&self) -> usize {
        self.frames.len()
    }
}

#[cfg(test)]
pub(crate) fn test_tool_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_probe() -> &'static str {
        r#"{"streams":[{"width":1280,"height":720,"duration":"12.500000","r_frame_rate":"30000/1001"}],"format":{"duration":"12.500000"}}"#
    }

    #[test]
    fn video_detection_covers_kind_mime_and_extension() {
        let attachment = |kind: &str, mime: &str, path: &str| AttachmentRef {
            id: "a".into(),
            kind: kind.into(),
            mime: mime.into(),
            name: None,
            path: path.into(),
            sha256: "h".into(),
            bytes: 1,
            width: None,
            height: None,
        };
        assert!(is_video_attachment(&attachment(
            "file",
            "video/mp4",
            "x.bin"
        )));
        assert!(is_video_attachment(&attachment(
            "video",
            "application/octet-stream",
            "x.bin"
        )));
        assert!(is_video_attachment(&attachment(
            "file",
            "application/octet-stream",
            "x.webm"
        )));
        assert!(!is_video_attachment(&attachment(
            "image",
            "image/png",
            "x.png"
        )));
        assert!(is_video_path(Path::new("clip.MP4")));
        assert!(is_gif_path(Path::new("anim.gif")));
    }

    #[test]
    fn probe_json_parses_dimensions_duration_and_fps() {
        let info = parse_probe_json(sample_probe()).unwrap();
        assert_eq!(info.width, 1280);
        assert_eq!(info.height, 720);
        assert_eq!(info.duration_ms, 12_500);
        assert_eq!(info.fps_x100, 2997);
        assert_eq!(info.duration_label(), "0:12");
        assert_eq!(info.resolution_label(), "1280x720");
        assert_eq!(video_info_label(&info), "0:12 · 1280x720");
        assert!(parse_probe_json("{}").is_none());
        assert_eq!(format_duration(3_723_000), "1:02:03");
    }

    #[cfg(unix)]
    fn fake_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn fake_ffprobe_and_ffmpeg_produce_a_rendered_poster() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("clip.mp4");
        std::fs::write(&video, b"not really a video").unwrap();
        let probe = fake_script(
            dir.path(),
            "ffprobe",
            &format!("printf '%s' '{}'", sample_probe()),
        );
        let poster_png = dir.path().join("poster.png");
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgba8(160, 90)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        std::fs::write(&poster_png, &bytes).unwrap();
        let ffmpeg = fake_script(
            dir.path(),
            "ffmpeg",
            &format!("cat '{}'", poster_png.display()),
        );

        let info = probe_with(&video, probe.to_str().unwrap()).unwrap();
        assert_eq!(info.width, 1280);
        let png = extract_poster_png_with(&video, 160, 90, ffmpeg.to_str().unwrap()).unwrap();
        assert_eq!(png, bytes);
        let cols = 10;
        let rows = 3;
        let image_id = terminal_image::image_id_for(&video, info.width, info.height, cols, rows);
        let rendered = terminal_image::render_png_bytes_exact(
            &png,
            cols,
            rows,
            ImageProtocol::Kitty,
            image_id,
        )
        .unwrap();
        assert_eq!(rendered.cols, cols);
        assert_eq!(rendered.rows, rows);
        assert!(rendered.transmit.contains(&format!("i={image_id}")));
    }

    #[test]
    fn gif_playback_loads_frames_with_shared_image_id_and_delays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("anim.gif");
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new_with_speed(
                std::io::Cursor::new(&mut bytes),
                10,
            );
            let frame1 = image::Frame::from_parts(
                RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(100, 1),
            );
            let frame2 = image::Frame::from_parts(
                RgbaImage::from_pixel(16, 16, image::Rgba([0, 255, 0, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(100, 1),
            );
            encoder.encode_frames([frame1, frame2]).unwrap();
        }
        std::fs::write(&path, &bytes).unwrap();
        let mut playback = GifPlayback::load(&path, 2, 1, 4242, ImageProtocol::Kitty).unwrap();
        assert_eq!(playback.frame_count(), 2);
        assert!(playback.frames[0].transmit.contains("i=4242"));
        assert!(playback.frames[1].transmit.contains("i=4242"));
        assert!(playback.poll(Instant::now()).is_none());
        let frame = playback
            .poll(Instant::now() + Duration::from_millis(150))
            .unwrap();
        assert_eq!(frame.cols, 2);
        assert_eq!(frame.rows, 1);
    }

    #[cfg(unix)]
    #[test]
    fn video_playback_reads_raw_frames_and_encodes_with_same_id() {
        let _lock = test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("clip.mp4");
        std::fs::write(&video, b"fake").unwrap();
        let (w, h) = playback_frame_size(10, 3);
        let frame = vec![200u8; (w * h * 4) as usize];
        let raw_path = dir.path().join("frame.raw");
        std::fs::write(&raw_path, &frame).unwrap();
        let ffmpeg = fake_script(
            dir.path(),
            "ffmpeg",
            &format!("cat '{}'", raw_path.display()),
        );
        set_test_tools(Some(ffmpeg.to_string_lossy().into_owned()), None);
        let mut playback = VideoPlayback::start(&video, 777, 10, 3, "poster".into()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut got = None;
        while Instant::now() < deadline {
            if let Some(bytes) = playback.drain_latest_frame() {
                got = Some(bytes);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let bytes = got.expect("decoder should produce a frame");
        assert_eq!(bytes.len(), frame.len());
        let transmit = playback.encode_frame(&bytes).unwrap();
        assert!(transmit.contains("i=777"));
        playback.toggle_pause();
        assert!(playback.paused);
        assert!(!playback.is_playing());
        assert!(playback.drain_latest_frame().is_none());
        playback.toggle_pause();
        assert!(!playback.paused);
        assert!(playback.is_playing());
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut resumed = None;
        while Instant::now() < deadline {
            if let Some(bytes) = playback.drain_latest_frame() {
                resumed = Some(bytes);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(resumed.is_some(), "resumed playback should decode frames");
        clear_test_tools();
    }
}
