// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Inline right-panel video playback decoded by ffmpeg and painted with
//! truecolor half-block cells so it works inside any terminal protocol.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use image::RgbaImage;

use crate::terminal_image::{self, ImageProtocol, RenderedImage};
use crate::video::VideoInfo;

const FPS: u32 = 8;
const FRAME_MS: u64 = 1000 / FPS as u64;
pub(in crate::right_panel) const SEEK_STEP_MS: i64 = 5000;
const MAX_COLS: usize = 400;
const MAX_ROWS: usize = 200;

pub(in crate::right_panel) struct MediaVideo {
    pub(in crate::right_panel) path: PathBuf,
    pub(in crate::right_panel) cols: usize,
    pub(in crate::right_panel) rows: usize,
    pub(in crate::right_panel) max_cols: usize,
    pub(in crate::right_panel) max_rows: usize,
    pub(in crate::right_panel) duration_ms: u64,
    pub(in crate::right_panel) position_ms: u64,
    pub(in crate::right_panel) paused: bool,
    pub(in crate::right_panel) finished: bool,
    pub(in crate::right_panel) error: Option<String>,
    pub(in crate::right_panel) frame: Option<Arc<RenderedImage>>,
    frame_w: u32,
    frame_h: u32,
    last_frame: Option<RgbaImage>,
    received_any: bool,
    decoder: Option<Decoder>,
    info: Option<VideoInfo>,
}

impl MediaVideo {
    pub(in crate::right_panel) fn new(
        path: &Path,
        info: Option<VideoInfo>,
        max_cols: usize,
        max_rows: usize,
    ) -> Self {
        let max_cols = max_cols.clamp(1, MAX_COLS);
        let max_rows = max_rows.clamp(1, MAX_ROWS);
        let (cols, rows) = media_grid(info.as_ref(), max_cols, max_rows);
        Self {
            path: path.to_path_buf(),
            cols,
            rows,
            max_cols,
            max_rows,
            duration_ms: info.as_ref().map_or(0, |value| value.duration_ms),
            position_ms: 0,
            paused: true,
            finished: false,
            error: None,
            frame: None,
            frame_w: cols as u32,
            frame_h: (rows * 2) as u32,
            last_frame: None,
            received_any: false,
            decoder: None,
            info,
        }
    }

    pub(in crate::right_panel) fn is_playing(&self) -> bool {
        !self.paused && !self.finished && self.decoder.is_some()
    }

    pub(in crate::right_panel) fn play(&mut self) {
        if self.finished {
            self.position_ms = 0;
            self.finished = false;
        }
        self.paused = false;
        self.error = None;
        self.spawn_decoder();
    }

    pub(in crate::right_panel) fn pause(&mut self) {
        if !self.paused {
            self.paused = true;
            self.decoder = None;
        }
    }

    pub(in crate::right_panel) fn toggle_pause(&mut self) {
        if self.paused || self.finished {
            self.play();
        } else {
            self.pause();
        }
    }

    pub(in crate::right_panel) fn seek(&mut self, delta_ms: i64) {
        let upper = if self.duration_ms > 0 {
            self.duration_ms as i64
        } else {
            i64::MAX / 2
        };
        self.position_ms = (self.position_ms as i64)
            .saturating_add(delta_ms)
            .clamp(0, upper) as u64;
        self.finished = false;
        if !self.paused {
            self.spawn_decoder();
        }
    }

    pub(in crate::right_panel) fn replay(&mut self) {
        self.position_ms = 0;
        self.finished = false;
        self.frame = None;
        self.last_frame = None;
        self.received_any = false;
        self.play();
    }

    pub(in crate::right_panel) fn resize(&mut self, max_cols: usize, max_rows: usize) -> bool {
        let max_cols = max_cols.clamp(1, MAX_COLS);
        let max_rows = max_rows.clamp(1, MAX_ROWS);
        if self.max_cols == max_cols && self.max_rows == max_rows {
            return false;
        }
        self.max_cols = max_cols;
        self.max_rows = max_rows;
        let (cols, rows) = media_grid(self.info.as_ref(), max_cols, max_rows);
        if cols == self.cols && rows == self.rows {
            return false;
        }
        self.cols = cols;
        self.rows = rows;
        self.frame_w = cols as u32;
        self.frame_h = (rows * 2) as u32;
        let mut changed = false;
        if let Some(image) = self.last_frame.as_ref()
            && let Some(rendered) = terminal_image::render_rgba_frame(
                image,
                self.cols,
                self.rows,
                ImageProtocol::Unicode,
                0,
            )
        {
            self.frame = Some(Arc::new(rendered));
            changed = true;
        }
        if !self.paused && !self.finished {
            self.spawn_decoder();
        }
        changed
    }

    pub(in crate::right_panel) fn drain_latest(&mut self) -> bool {
        if self.paused {
            return false;
        }
        let mut latest = None;
        let mut disconnected = false;
        if let Some(decoder) = self.decoder.as_ref() {
            loop {
                match decoder.receiver.try_recv() {
                    Ok((timestamp, rgba)) => latest = Some((timestamp, rgba)),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        let mut changed = false;
        if let Some((timestamp, rgba)) = latest {
            self.received_any = true;
            self.position_ms = if self.duration_ms > 0 {
                timestamp.min(self.duration_ms)
            } else {
                timestamp
            };
            if let Some(image) = RgbaImage::from_raw(self.frame_w, self.frame_h, rgba)
                && let Some(rendered) = terminal_image::render_rgba_frame(
                    &image,
                    self.cols,
                    self.rows,
                    ImageProtocol::Unicode,
                    0,
                )
            {
                self.frame = Some(Arc::new(rendered));
                self.last_frame = Some(image);
                changed = true;
            }
        }
        if disconnected {
            self.decoder = None;
            if !self.finished {
                self.finished = true;
                changed = true;
            }
            if !self.received_any {
                let at_end = self.duration_ms > 0
                    && self.position_ms >= self.duration_ms.saturating_sub(FRAME_MS);
                if !at_end {
                    self.paused = true;
                    if self.error.is_none() {
                        self.error = Some("无法解码视频（按 o 或点击使用外部播放器）".to_owned());
                        changed = true;
                    }
                }
            } else if self.duration_ms > 0 {
                self.position_ms = self.duration_ms;
            }
        }
        changed
    }

    fn spawn_decoder(&mut self) {
        self.decoder = None;
        match Decoder::spawn(&self.path, self.frame_w, self.frame_h, self.position_ms) {
            Some(decoder) => self.decoder = Some(decoder),
            None => {
                self.paused = true;
                self.error =
                    Some("未找到 ffmpeg，无法内联播放（按 o 或点击使用外部播放器）".to_owned());
            }
        }
    }
}

fn media_grid(info: Option<&VideoInfo>, max_cols: usize, max_rows: usize) -> (usize, usize) {
    match info {
        Some(info) if info.width > 0 && info.height > 0 => {
            terminal_image::grid_for_fill(info.width, info.height, max_cols, max_rows)
        }
        _ => (max_cols, max_rows),
    }
}

struct Decoder {
    receiver: Receiver<(u64, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    handle: Option<JoinHandle<()>>,
}

impl Decoder {
    fn spawn(path: &Path, width: u32, height: u32, start_ms: u64) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let program = crate::video::ffmpeg_program();
        let mut command = Command::new(program);
        command.args(["-v", "error", "-nostdin"]);
        if start_ms > 0 {
            command.args(["-ss", &format!("{:.3}", start_ms as f64 / 1000.0)]);
        }
        command
            .arg("-i")
            .arg(path)
            .args([
                "-an",
                "-vf",
                &format!("fps={FPS},scale={width}:{height}"),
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
        let (tx, rx): (SyncSender<(u64, Vec<u8>)>, Receiver<(u64, Vec<u8>)>) =
            mpsc::sync_channel(4);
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
            let mut index = 0u64;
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
                let timestamp = start_ms.saturating_add(index.saturating_mul(FRAME_MS));
                if tx.try_send((timestamp, frame.clone())).is_err() {
                    // The UI drains at frame cadence; skip only when far behind.
                }
                index += 1;
                next_due = Instant::now() + Duration::from_millis(FRAME_MS);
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

impl Drop for Decoder {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    fn fake_ffmpeg(dir: &Path, frames: &[u8]) -> PathBuf {
        let raw = dir.join("frames.raw");
        std::fs::write(&raw, frames).unwrap();
        let script = dir.join("ffmpeg");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ni=0\nwhile [ $i -lt 100 ]; do cat '{}'; sleep 0.05; i=$((i+1)); done\n",
                raw.display()
            ),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        script
    }

    #[test]
    fn playback_paces_frames_in_real_time() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        let video_path = dir.path().join("clip.mp4");
        std::fs::write(&video_path, b"fake").unwrap();
        let info = VideoInfo {
            width: 160,
            height: 160,
            duration_ms: 500,
            fps_x100: 800,
        };
        let frame_size = 20 * 20 * 4;
        let raw = dir.path().join("frames.raw");
        std::fs::write(&raw, vec![9u8; frame_size * 4]).unwrap();
        let script = dir.path().join("ffmpeg");
        std::fs::write(&script, format!("#!/bin/sh\ncat '{}'\n", raw.display())).unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
        crate::video::set_test_tools(Some(script.to_string_lossy().into_owned()), None);
        let mut video = MediaVideo::new(&video_path, Some(info), 20, 10);
        let started = Instant::now();
        video.play();
        while !video.finished && started.elapsed() < Duration::from_secs(3) {
            let _ = video.drain_latest();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(video.finished);
        assert!(started.elapsed() >= Duration::from_millis(250));
        crate::video::clear_test_tools();
    }

    #[test]
    fn playback_pause_seek_replay_and_missing_ffmpeg() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        let video_path = dir.path().join("clip.mp4");
        std::fs::write(&video_path, b"fake").unwrap();
        let info = VideoInfo {
            width: 160,
            height: 160,
            duration_ms: 12_000,
            fps_x100: 800,
        };
        let mut video = MediaVideo::new(&video_path, Some(info), 20, 10);
        assert_eq!((video.cols, video.rows), (20, 10));
        let frame_size = 20 * 20 * 4;
        let script = fake_ffmpeg(dir.path(), &vec![7u8; frame_size * 4]);
        crate::video::set_test_tools(Some(script.to_string_lossy().into_owned()), None);

        video.play();
        let deadline = Instant::now() + Duration::from_secs(3);
        while video.frame.is_none() && Instant::now() < deadline {
            let _ = video.drain_latest();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(video.frame.is_some());
        assert!(video.is_playing());

        video.pause();
        assert!(video.paused);
        assert!(!video.drain_latest());
        assert!(video.frame.is_some());

        let before_seek = video.position_ms;
        video.seek(5_000);
        assert_eq!(video.position_ms, before_seek + 5_000);
        video.seek(-5_000);
        assert_eq!(video.position_ms, before_seek);

        video.replay();
        assert!(!video.paused);
        assert_eq!(video.position_ms, 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        while video.position_ms == 0 && Instant::now() < deadline {
            let _ = video.drain_latest();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(video.position_ms > 0);

        video.pause();
        let missing = dir.path().join("missing-ffmpeg");
        crate::video::set_test_tools(Some(missing.to_string_lossy().into_owned()), None);
        let mut failed = MediaVideo::new(&video_path, None, 20, 10);
        failed.play();
        assert!(failed.paused);
        assert!(failed.error.is_some());
        assert!(!failed.is_playing());

        crate::video::clear_test_tools();
    }

    #[test]
    fn paused_video_resize_re_renders_current_frame() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        let video_path = dir.path().join("clip.mp4");
        std::fs::write(&video_path, b"fake").unwrap();
        let info = VideoInfo {
            width: 160,
            height: 160,
            duration_ms: 12_000,
            fps_x100: 800,
        };
        let mut video = MediaVideo::new(&video_path, Some(info), 20, 10);
        assert_eq!((video.cols, video.rows), (20, 10));
        let frame_size = 20 * 20 * 4;
        let script = fake_ffmpeg(dir.path(), &vec![7u8; frame_size * 4]);
        crate::video::set_test_tools(Some(script.to_string_lossy().into_owned()), None);
        video.play();
        let deadline = Instant::now() + Duration::from_secs(3);
        while video.frame.is_none() && Instant::now() < deadline {
            let _ = video.drain_latest();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(video.frame.is_some());
        video.pause();
        assert!(video.resize(40, 20));
        assert_eq!((video.cols, video.rows), (40, 20));
        let frame = video.frame.as_ref().expect("paused frame");
        assert_eq!((frame.cols, frame.rows), (40, 20));
        crate::video::clear_test_tools();
    }
}
