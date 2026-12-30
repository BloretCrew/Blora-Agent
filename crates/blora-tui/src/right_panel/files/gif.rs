// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Animated GIF playback for the right-panel file preview.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::terminal_image::{self, ImageProtocol, RenderedImage};
use crate::video::GifPlayback;

const MAX_COLS: usize = 400;
const MAX_ROWS: usize = 200;

pub(in crate::right_panel) struct MediaGif {
    path: PathBuf,
    source: (u32, u32),
    playback: GifPlayback,
    pub(in crate::right_panel) cols: usize,
    pub(in crate::right_panel) rows: usize,
    max_cols: usize,
    max_rows: usize,
    pub(in crate::right_panel) paused: bool,
    pub(in crate::right_panel) frame: Option<Arc<RenderedImage>>,
}

impl MediaGif {
    pub(in crate::right_panel) fn load(
        path: &Path,
        dimensions: Option<(u32, u32)>,
        max_cols: usize,
        max_rows: usize,
        paused: bool,
    ) -> Option<Self> {
        let source = dimensions.or_else(|| image::image_dimensions(path).ok())?;
        if source.0 == 0 || source.1 == 0 {
            return None;
        }
        let max_cols = max_cols.clamp(1, MAX_COLS);
        let max_rows = max_rows.clamp(1, MAX_ROWS);
        let (cols, rows) = terminal_image::grid_for(source.0, source.1, max_cols, max_rows);
        let playback = GifPlayback::load(path, cols, rows, 0, ImageProtocol::Unicode)?;
        let frame = playback.current_frame();
        Some(Self {
            path: path.to_path_buf(),
            source,
            playback,
            cols,
            rows,
            max_cols,
            max_rows,
            paused,
            frame,
        })
    }

    pub(in crate::right_panel) fn is_playing(&self) -> bool {
        !self.paused
    }

    pub(in crate::right_panel) fn toggle_pause(&mut self, now: Instant) {
        self.paused = !self.paused;
        if !self.paused {
            self.playback.resume(now);
        }
    }

    pub(in crate::right_panel) fn poll(&mut self, now: Instant) -> bool {
        if self.paused {
            return false;
        }
        if let Some(frame) = self.playback.poll(now) {
            self.frame = Some(frame);
            return true;
        }
        false
    }

    pub(in crate::right_panel) fn resize(&mut self, max_cols: usize, max_rows: usize) -> bool {
        let max_cols = max_cols.clamp(1, MAX_COLS);
        let max_rows = max_rows.clamp(1, MAX_ROWS);
        if self.max_cols == max_cols && self.max_rows == max_rows {
            return false;
        }
        self.max_cols = max_cols;
        self.max_rows = max_rows;
        let (cols, rows) =
            terminal_image::grid_for(self.source.0, self.source.1, max_cols, max_rows);
        if cols == self.cols && rows == self.rows {
            return false;
        }
        let Some(playback) = GifPlayback::load(&self.path, cols, rows, 0, ImageProtocol::Unicode)
        else {
            return false;
        };
        self.cols = cols;
        self.rows = rows;
        self.frame = playback.current_frame();
        self.playback = playback;
        true
    }
}
