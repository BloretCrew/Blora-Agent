// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Terminal inline images: capability detection, bounded decoding, and Kitty
//! Unicode-placeholder / truecolor half-block encoders.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use image::ImageDecoder as _;
use image::ImageFormat;
use image::ImageReader;
use image::Limits;
use image::imageops::FilterType;
use image::metadata::Orientation;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

const CELL_W: u32 = 8;
const CELL_H: u32 = 16;
const MAX_COLS_KITTY: usize = 160;
const MAX_ROWS_KITTY: usize = 64;
const MAX_COLS_UNICODE: usize = 400;
const MAX_ROWS_UNICODE: usize = 200;
const MAX_DECODE_PIXELS: u64 = 40_000_000;
const MAX_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
const KITTY_PIXELS_PER_CELL_PIXEL: u32 = 2;
const KITTY_CHUNK_SIZE: usize = 4096;
const KITTY_IMAGE_ID_BASE: u32 = 0x8000;
const KITTY_IMAGE_ID_SPAN: u32 = 0x00ff_ffff - KITTY_IMAGE_ID_BASE;
const CACHE_MAX_ENTRIES: usize = 48;

const KITTY_PLACEHOLDER: char = '\u{10eeee}';
const KITTY_ROW_DIACRITICS: [char; 16] = [
    '\u{0305}', '\u{030d}', '\u{030e}', '\u{0310}', '\u{0312}', '\u{033d}', '\u{033e}', '\u{033f}',
    '\u{0346}', '\u{034a}', '\u{034b}', '\u{034c}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
];

/// Effective terminal image protocol. `Auto` is resolved before this type is
/// exposed; `Off` disables decoding and leaves transcript fallbacks intact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ImageProtocol {
    Kitty,
    Unicode,
    Off,
}

impl ImageProtocol {}

/// Resolve `BLORA_IMAGE_PROTOCOL=auto|kitty|unicode|off` from the environment.
///
/// `auto` is deliberately conservative: tmux/screen, VS Code/Cursor, and
/// WezTerm do not reliably paint Kitty Unicode placeholders, so they use the
/// universal half-block renderer instead.
pub(crate) fn resolve_protocol() -> ImageProtocol {
    let configured = std::env::var("BLORA_IMAGE_PROTOCOL").unwrap_or_default();
    resolve_protocol_from(&configured, |key| std::env::var(key).ok())
}

fn resolve_protocol_from(configured: &str, env: impl Fn(&str) -> Option<String>) -> ImageProtocol {
    let configured = configured.trim().to_ascii_lowercase();
    match configured.as_str() {
        "off" | "false" | "0" | "none" => return ImageProtocol::Off,
        "kitty" => return ImageProtocol::Kitty,
        "unicode" | "blocks" | "halfblock" => return ImageProtocol::Unicode,
        _ => {}
    }
    let get = |key: &str| env(key).unwrap_or_default();
    let term = get("TERM").to_ascii_lowercase();
    let program = get("TERM_PROGRAM").to_ascii_lowercase();
    if env("TMUX").is_some_and(|value| !value.is_empty())
        || env("STY").is_some_and(|value| !value.is_empty())
    {
        return ImageProtocol::Unicode;
    }
    if program == "vscode"
        || program == "cursor"
        || program == "wezterm"
        || env("WEZTERM_PANE").is_some_and(|value| !value.is_empty())
        || term.contains("wezterm")
    {
        return ImageProtocol::Unicode;
    }
    let kitty = env("KITTY_WINDOW_ID").is_some_and(|value| !value.is_empty())
        || env("GHOSTTY_RESOURCES_DIR").is_some_and(|value| !value.is_empty())
        || term.contains("kitty")
        || term.contains("ghostty")
        || program == "kitty"
        || program == "ghostty";
    if kitty {
        ImageProtocol::Kitty
    } else {
        ImageProtocol::Unicode
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rgba {
    pub(crate) r: u8,
    pub(crate) g: u8,
    pub(crate) b: u8,
    pub(crate) a: u8,
}

impl Rgba {
    fn from_pixel(pixel: &image::Rgba<u8>) -> Self {
        Self {
            r: pixel[0],
            g: pixel[1],
            b: pixel[2],
            a: pixel[3],
        }
    }

    fn color(self) -> Color {
        Color::Rgb(self.r, self.g, self.b)
    }

    fn visible(self) -> bool {
        self.a >= 32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HalfBlockCell {
    pub(crate) top: Rgba,
    pub(crate) bottom: Rgba,
}

/// A decoded image laid out for one terminal protocol.
#[derive(Clone, Debug)]
pub(crate) struct RenderedImage {
    pub(crate) mode: ImageProtocol,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) image_id: u32,
    pub(crate) color: Color,
    pub(crate) transmit: String,
    placeholder_rows: Vec<String>,
    pub(crate) cells: Vec<Vec<HalfBlockCell>>,
}

impl RenderedImage {
    /// Ordinary ratatui lines: Kitty placeholders or truecolor half-blocks.
    pub(crate) fn lines(&self) -> Vec<Line<'static>> {
        match self.mode {
            ImageProtocol::Kitty => self
                .placeholder_rows
                .iter()
                .map(|row| Line::from(Span::styled(row.clone(), Style::default().fg(self.color))))
                .collect(),
            ImageProtocol::Unicode => self
                .cells
                .iter()
                .map(|row| Line::from(row.iter().map(half_block_span).collect::<Vec<_>>()))
                .collect(),
            ImageProtocol::Off => Vec::new(),
        }
    }

    /// Lines with 24-bit SGR escapes for notice boxes that do not use ratatui spans.
    pub(crate) fn lines_as_ansi(&self) -> Vec<String> {
        let mut out = Vec::new();
        for line in self.lines() {
            let mut row = String::new();
            for span in &line.spans {
                if let Some(bg) = span.style.bg {
                    push_bg(&mut row, bg);
                }
                if let Some(fg) = span.style.fg {
                    push_fg(&mut row, fg);
                }
                row.push_str(&span.content);
                row.push_str("\x1b[0m");
            }
            out.push(row);
        }
        out
    }

    pub(crate) fn transmit_sequence(&self) -> Option<&str> {
        (self.mode == ImageProtocol::Kitty && !self.transmit.is_empty()).then_some(&self.transmit)
    }
}

fn half_block_span(cell: &HalfBlockCell) -> Span<'static> {
    let top = cell.top;
    let bottom = cell.bottom;
    match (top.visible(), bottom.visible()) {
        (false, false) => Span::styled(" ", Style::default()),
        (true, false) => Span::styled("▀", Style::default().fg(top.color())),
        (false, true) => Span::styled("▄", Style::default().fg(bottom.color())),
        (true, true) => Span::styled("▀", Style::default().fg(top.color()).bg(bottom.color())),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    path: String,
    modified_ns: u128,
    len: u64,
    max_cols: usize,
    max_rows: usize,
    protocol: ImageProtocol,
    fill: bool,
}

struct ImageCache {
    entries: HashMap<CacheKey, Arc<RenderedImage>>,
    order: Vec<CacheKey>,
}

impl ImageCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
        }
    }

    fn get(&mut self, key: &CacheKey) -> Option<Arc<RenderedImage>> {
        let entry = self.entries.get(key).cloned()?;
        self.order.retain(|item| item != key);
        self.order.push(key.clone());
        Some(entry)
    }

    fn insert(&mut self, key: CacheKey, image: Arc<RenderedImage>) {
        self.entries.insert(key.clone(), image);
        self.order.push(key);
        while self.order.len() > CACHE_MAX_ENTRIES {
            let oldest = self.order.remove(0);
            self.entries.remove(&oldest);
        }
    }
}

fn cache() -> &'static Mutex<ImageCache> {
    static CACHE: OnceLock<Mutex<ImageCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ImageCache::new()))
}

/// Render a local image for the current terminal protocol. Returns `None`
/// when the protocol is off, the file cannot be decoded, or it exceeds the
/// preview bounds; callers keep their text fallback in that case.
pub(crate) fn render_image(
    path: &Path,
    max_cols: usize,
    max_rows: usize,
    protocol: ImageProtocol,
) -> Option<Arc<RenderedImage>> {
    if protocol == ImageProtocol::Off {
        return None;
    }
    render_cached(path, max_cols, max_rows, protocol, false)
}

fn render_cached(
    path: &Path,
    max_cols: usize,
    max_rows: usize,
    protocol: ImageProtocol,
    fill: bool,
) -> Option<Arc<RenderedImage>> {
    let (limit_cols, limit_rows) = match protocol {
        ImageProtocol::Kitty => (MAX_COLS_KITTY, MAX_ROWS_KITTY),
        ImageProtocol::Unicode => (MAX_COLS_UNICODE, MAX_ROWS_UNICODE),
        ImageProtocol::Off => return None,
    };
    let max_cols = max_cols.clamp(1, limit_cols);
    let max_rows = max_rows.clamp(1, limit_rows);
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    let key = CacheKey {
        path: path.to_string_lossy().into_owned(),
        modified_ns,
        len: metadata.len(),
        max_cols,
        max_rows,
        protocol,
        fill,
    };
    if let Some(hit) = cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Some(hit);
    }
    let image = render_uncached_with_fit(path, max_cols, max_rows, protocol, fill)?;
    let image = Arc::new(image);
    cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, Arc::clone(&image));
    Some(image)
}

fn render_uncached_with_fit(
    path: &Path,
    max_cols: usize,
    max_rows: usize,
    protocol: ImageProtocol,
    fill: bool,
) -> Option<RenderedImage> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let raw_width = decoder.dimensions().0;
    let raw_height = decoder.dimensions().1;
    if raw_width == 0 || raw_height == 0 {
        return None;
    }
    let raw_pixels = u64::from(raw_width).saturating_mul(u64::from(raw_height));
    if raw_pixels > MAX_DECODE_PIXELS {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let swapped = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let (width, height) = if swapped {
        (raw_height, raw_width)
    } else {
        (raw_width, raw_height)
    };
    let (cols, rows) = if fill {
        grid_for_fill(width, height, max_cols, max_rows)
    } else {
        grid_for(width, height, max_cols, max_rows)
    };
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let image_id = image_id_for(path, width, height, cols, rows);
    render_dynamic_image(image, cols, rows, protocol, image_id)
}

fn render_dynamic_image(
    image: image::DynamicImage,
    cols: usize,
    rows: usize,
    protocol: ImageProtocol,
    image_id: u32,
) -> Option<RenderedImage> {
    if protocol == ImageProtocol::Unicode {
        let target_w = cols as u32;
        let target_h = rows as u32 * 2;
        let resized = image
            .resize_exact(target_w, target_h, FilterType::Lanczos3)
            .to_rgba8();
        let mut cells = Vec::with_capacity(rows);
        for y in 0..rows {
            let mut row = Vec::with_capacity(cols);
            for x in 0..cols {
                let top = Rgba::from_pixel(resized.get_pixel(x as u32, (y * 2) as u32));
                let bottom_y = ((y * 2 + 1) as u32).min(target_h.saturating_sub(1));
                let bottom = Rgba::from_pixel(resized.get_pixel(x as u32, bottom_y));
                row.push(HalfBlockCell { top, bottom });
            }
            cells.push(row);
        }
        return Some(RenderedImage {
            mode: protocol,
            cols,
            rows,
            image_id: 0,
            color: Color::Reset,
            transmit: String::new(),
            placeholder_rows: Vec::new(),
            cells,
        });
    }

    let target_w = (cols as u32)
        .saturating_mul(CELL_W)
        .saturating_mul(KITTY_PIXELS_PER_CELL_PIXEL);
    let target_h = (rows as u32)
        .saturating_mul(CELL_H)
        .saturating_mul(KITTY_PIXELS_PER_CELL_PIXEL);
    let resized = image.resize_exact(target_w, target_h, FilterType::Lanczos3);
    let mut png = Vec::new();
    resized
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    let transmit = encode_kitty_virtual(&png, image_id, cols, rows);
    let placeholder_rows = kitty_placeholder_rows(cols, rows);
    Some(RenderedImage {
        mode: ImageProtocol::Kitty,
        cols,
        rows,
        image_id,
        color: Color::Rgb(
            ((image_id >> 16) & 0xff) as u8,
            ((image_id >> 8) & 0xff) as u8,
            (image_id & 0xff) as u8,
        ),
        transmit,
        placeholder_rows,
        cells: Vec::new(),
    })
}

pub(crate) fn grid_for(
    width: u32,
    height: u32,
    max_cols: usize,
    max_rows: usize,
) -> (usize, usize) {
    let natural_cols = (width as usize).div_ceil(CELL_W as usize);
    let mut cols = natural_cols.clamp(1, max_cols);
    let mut rows = ((cols as f64) * f64::from(height) / f64::from(width) * 0.5).round() as usize;
    rows = rows.max(1);
    if rows > max_rows {
        rows = max_rows;
        cols = ((rows as f64) * f64::from(width) / f64::from(height) * 2.0).round() as usize;
        cols = cols.clamp(1, max_cols);
    }
    (cols, rows)
}

pub(crate) fn grid_for_fill(
    width: u32,
    height: u32,
    max_cols: usize,
    max_rows: usize,
) -> (usize, usize) {
    let mut cols = max_cols.max(1);
    let mut rows = ((cols as f64) * f64::from(height) / f64::from(width) * 0.5).round() as usize;
    rows = rows.max(1);
    if rows > max_rows {
        rows = max_rows.max(1);
        cols = ((rows as f64) * f64::from(width) / f64::from(height) * 2.0).round() as usize;
        cols = cols.max(1);
    }
    (
        cols.clamp(1, max_cols.max(1)),
        rows.clamp(1, max_rows.max(1)),
    )
}

pub(crate) fn image_id_for(path: &Path, width: u32, height: u32, cols: usize, rows: usize) -> u32 {
    let metadata = std::fs::metadata(path).ok();
    let modified_ns = metadata
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    let len = metadata.as_ref().map_or(0, std::fs::Metadata::len);
    let key = format!(
        "{}:{modified_ns}:{len}:{width}x{height}:{cols}x{rows}",
        path.to_string_lossy()
    );
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    KITTY_IMAGE_ID_BASE + (hash % u64::from(KITTY_IMAGE_ID_SPAN)) as u32
}

pub(crate) fn encode_kitty_virtual(png: &[u8], image_id: u32, cols: usize, rows: usize) -> String {
    let payload = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png);
    let chunks = payload
        .as_bytes()
        .chunks(KITTY_CHUNK_SIZE)
        .collect::<Vec<_>>();
    let mut out = String::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let last = index + 1 == chunks.len();
        let more = usize::from(!last);
        if index == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,U=1,i={image_id},c={cols},r={rows},f=100,q=2,m={more};"
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};"));
        }
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\x1b\\");
    }
    out
}

fn kitty_placeholder_rows(cols: usize, rows: usize) -> Vec<String> {
    let cols = cols.max(1);
    (0..rows.max(1))
        .map(|row| {
            let diacritic = KITTY_ROW_DIACRITICS[row.min(KITTY_ROW_DIACRITICS.len() - 1)];
            let mut line = String::new();
            line.push(KITTY_PLACEHOLDER);
            line.push(diacritic);
            for _ in 1..cols {
                line.push(KITTY_PLACEHOLDER);
            }
            line
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([
                (x * 255 / width.max(1)) as u8,
                (y * 255 / height.max(1)) as u8,
                128,
                255,
            ])
        });
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn write_png(name: &str, width: u32, height: u32) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, png_bytes(width, height)).unwrap();
        (dir, path)
    }

    #[test]
    fn protocol_detection_prefers_kitty_and_falls_back_conservatively() {
        let env = |key: &str| match key {
            "TERM" => Some("xterm-kitty".to_owned()),
            _ => None,
        };
        assert_eq!(resolve_protocol_from("auto", env), ImageProtocol::Kitty);
        assert_eq!(
            resolve_protocol_from("auto", |key| match key {
                "TERM" => Some("xterm-kitty".to_owned()),
                "TMUX" => Some("1".to_owned()),
                _ => None,
            }),
            ImageProtocol::Unicode
        );
        assert_eq!(
            resolve_protocol_from("auto", |key| match key {
                "TERM_PROGRAM" => Some("vscode".to_owned()),
                "KITTY_WINDOW_ID" => Some("1".to_owned()),
                _ => None,
            }),
            ImageProtocol::Unicode
        );
        assert_eq!(
            resolve_protocol_from("auto", |key| match key {
                "TERM_PROGRAM" => Some("wezterm".to_owned()),
                "KITTY_WINDOW_ID" => Some("1".to_owned()),
                _ => None,
            }),
            ImageProtocol::Unicode
        );
        assert_eq!(resolve_protocol_from("off", env), ImageProtocol::Off);
        assert_eq!(
            resolve_protocol_from("unicode", env),
            ImageProtocol::Unicode
        );
        assert_eq!(resolve_protocol_from("kitty", env), ImageProtocol::Kitty);
    }

    #[test]
    fn grid_keeps_natural_width_and_caps_height() {
        assert_eq!(grid_for(80, 40, 64, 16), (10, 3));
        assert_eq!(grid_for(1600, 100, 64, 16), (64, 2));
        assert_eq!(grid_for(100, 1000, 64, 16), (3, 16));
    }

    #[test]
    fn half_block_encoding_handles_transparency() {
        let transparent = Rgba {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
        let red = Rgba {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        };
        assert_eq!(
            half_block_span(&HalfBlockCell {
                top: transparent,
                bottom: transparent
            })
            .content,
            " "
        );
        assert_eq!(
            half_block_span(&HalfBlockCell {
                top: red,
                bottom: transparent
            })
            .content,
            "▀"
        );
        assert_eq!(
            half_block_span(&HalfBlockCell {
                top: transparent,
                bottom: red
            })
            .content,
            "▄"
        );
        assert_eq!(
            half_block_span(&HalfBlockCell {
                top: red,
                bottom: red
            })
            .content,
            "▀"
        );
    }

    #[test]
    fn rendered_images_have_expected_dimensions_and_stable_ids() {
        let (_dir, path) = write_png("sample.png", 80, 40);
        let kitty = render_uncached_with_fit(&path, 32, 16, ImageProtocol::Kitty, false).unwrap();
        assert_eq!(kitty.mode, ImageProtocol::Kitty);
        assert_eq!(kitty.cols, 10);
        assert_eq!(kitty.rows, 3);
        assert!(kitty.transmit.starts_with("\x1b_Ga=T,U=1,"));
        assert_eq!(kitty.placeholder_rows.len(), 3);
        assert_eq!(kitty.placeholder_rows[0].chars().count(), 11);
        let again = render_uncached_with_fit(&path, 32, 16, ImageProtocol::Kitty, false).unwrap();
        assert_eq!(kitty.image_id, again.image_id);

        let unicode =
            render_uncached_with_fit(&path, 32, 16, ImageProtocol::Unicode, false).unwrap();
        assert_eq!(unicode.mode, ImageProtocol::Unicode);
        assert_eq!(unicode.cells.len(), 3);
        assert_eq!(unicode.cells[0].len(), 10);
        assert!(unicode.transmit.is_empty());
    }

    #[test]
    fn oversized_images_are_rejected_before_decode() {
        let (_dir, path) = write_png("large.png", 7000, 6000);
        assert!(render_uncached_with_fit(&path, 32, 16, ImageProtocol::Unicode, false).is_none());
    }
}

/// Decode PNG bytes into an image with an exact cell grid (used for video posters).
pub(crate) fn render_png_bytes_exact(
    png: &[u8],
    cols: usize,
    rows: usize,
    protocol: ImageProtocol,
    image_id: u32,
) -> Option<RenderedImage> {
    if protocol == ImageProtocol::Off || cols == 0 || rows == 0 {
        return None;
    }
    let image = image::load_from_memory_with_format(png, ImageFormat::Png).ok()?;
    render_dynamic_image(image, cols, rows, protocol, image_id)
}

/// Render one RGBA frame (GIF playback) on an exact cell grid.
pub(crate) fn render_rgba_frame(
    rgba: &image::RgbaImage,
    cols: usize,
    rows: usize,
    protocol: ImageProtocol,
    image_id: u32,
) -> Option<RenderedImage> {
    if protocol == ImageProtocol::Off || cols == 0 || rows == 0 {
        return None;
    }
    render_dynamic_image(
        image::DynamicImage::ImageRgba8(rgba.clone()),
        cols,
        rows,
        protocol,
        image_id,
    )
}

/// Encode one RGBA video frame as a Kitty virtual-image transmit reusing `image_id`.
pub(crate) fn encode_rgba_kitty(
    rgba: &image::RgbaImage,
    image_id: u32,
    cols: usize,
    rows: usize,
) -> Option<String> {
    let target_w = (cols as u32)
        .saturating_mul(CELL_W)
        .saturating_mul(KITTY_PIXELS_PER_CELL_PIXEL);
    let target_h = (rows as u32)
        .saturating_mul(CELL_H)
        .saturating_mul(KITTY_PIXELS_PER_CELL_PIXEL);
    if target_w == 0 || target_h == 0 {
        return None;
    }
    let resized = image::DynamicImage::ImageRgba8(rgba.clone()).resize_exact(
        target_w,
        target_h,
        FilterType::Triangle,
    );
    let mut png = Vec::new();
    resized
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    Some(encode_kitty_virtual(&png, image_id, cols, rows))
}

/// Kitty delete-image sequence for cleanup.
pub(crate) fn kitty_delete_image(image_id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={image_id},q=2;\x1b\\")
}

fn push_fg(out: &mut String, color: Color) {
    if let Color::Rgb(r, g, b) = color {
        out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
    }
}

fn push_bg(out: &mut String, color: Color) {
    if let Color::Rgb(r, g, b) = color {
        out.push_str(&format!("\x1b[48;2;{r};{g};{b}m"));
    }
}

/// Render a compact preview always using truecolor half-blocks so the ANSI
/// string works inside bordered notice boxes without raw APC sequences.
pub(crate) fn render_preview_image(
    path: &Path,
    max_cols: usize,
    max_rows: usize,
) -> Option<Arc<RenderedImage>> {
    render_cached(path, max_cols, max_rows, ImageProtocol::Unicode, false)
}

/// Render an enlarged preview that fills the bounded box while preserving the
/// source aspect ratio. Always uses truecolor half-blocks for overlay drawing.
pub(crate) fn render_zoomed_image(
    path: &Path,
    max_cols: usize,
    max_rows: usize,
) -> Option<Arc<RenderedImage>> {
    render_cached(path, max_cols, max_rows, ImageProtocol::Unicode, true)
}

pub(crate) fn preview_cols() -> usize {
    40
}

pub(crate) fn preview_rows() -> usize {
    8
}
