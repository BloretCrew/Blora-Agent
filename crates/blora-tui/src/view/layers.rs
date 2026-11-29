// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Dialog transitions, backdrop blending, and cached layer compositing.

use super::*;

pub fn snapshot_region(source: &ratatui::buffer::Buffer, rect: Rect) -> ratatui::buffer::Buffer {
    let mut layer = ratatui::buffer::Buffer::empty(rect.intersection(source.area));
    copy_region(source, &mut layer);
    layer
}

pub fn copy_region(source: &ratatui::buffer::Buffer, target: &mut ratatui::buffer::Buffer) {
    let area = source.area.intersection(target.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            target[(x, y)] = source[(x, y)].clone();
        }
    }
}

pub fn retheme_layer(buffer: &mut ratatui::buffer::Buffer, old: Theme, new: Theme) {
    let colors = |t: Theme| {
        [
            t.bg,
            t.bg_raised,
            t.bg_select,
            t.text,
            t.text_dim,
            t.text_mute,
            t.rose,
            t.sage,
            t.amber,
            t.rust,
            t.hairline,
        ]
    };
    let before = colors(old);
    let after = colors(new);
    for cell in &mut buffer.content {
        if let Some(i) = before.iter().position(|color| *color == cell.fg) {
            cell.fg = after[i];
        }
        if let Some(i) = before.iter().position(|color| *color == cell.bg) {
            cell.bg = after[i];
        }
    }
}

pub fn color_rgb(color: Color, fallback: Color) -> (u8, u8, u8) {
    match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Reset => {
            if fallback == Color::Reset {
                (128, 128, 128)
            } else {
                color_rgb(fallback, Color::Reset)
            }
        }
        Color::Indexed(index) if index >= 232 => {
            let value = 8 + (index - 232) * 10;
            (value, value, value)
        }
        Color::Indexed(index) if index >= 16 => {
            let index = index - 16;
            let channel = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
            (
                channel(index / 36),
                channel(index / 6 % 6),
                channel(index % 6),
            )
        }
        _ => {
            let index = match color {
                Color::Black => 0,
                Color::Red => 1,
                Color::Green => 2,
                Color::Yellow => 3,
                Color::Blue => 4,
                Color::Magenta => 5,
                Color::Cyan => 6,
                Color::Gray => 7,
                Color::DarkGray => 8,
                Color::LightRed => 9,
                Color::LightGreen => 10,
                Color::LightYellow => 11,
                Color::LightBlue => 12,
                Color::LightMagenta => 13,
                Color::LightCyan => 14,
                Color::White => 15,
                Color::Indexed(n) => usize::from(n),
                _ => unreachable!(),
            };
            const ANSI: [(u8, u8, u8); 16] = [
                (0, 0, 0),
                (128, 0, 0),
                (0, 128, 0),
                (128, 128, 0),
                (0, 0, 128),
                (128, 0, 128),
                (0, 128, 128),
                (192, 192, 192),
                (128, 128, 128),
                (255, 0, 0),
                (0, 255, 0),
                (255, 255, 0),
                (0, 0, 255),
                (255, 0, 255),
                (0, 255, 255),
                (255, 255, 255),
            ];
            ANSI[index]
        }
    }
}

pub fn ease_backdrop_weight(weight: f64) -> f64 {
    let t = weight.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn dialog_backdrop_retain(depth: f64) -> f64 {
    0.72_f64.powf(depth.max(0.0)).max(0.35)
}

pub fn dim_region(buffer: &mut ratatui::buffer::Buffer, area: Rect, depth: f64, theme: &Theme) {
    if depth <= 0.0 {
        return;
    }
    // Compute from the freshly rendered layer to keep redraws and closing reversible.
    blend_region(buffer, area, dialog_backdrop_retain(depth), theme);
}

pub fn blend_region(buffer: &mut ratatui::buffer::Buffer, area: Rect, retain: f64, theme: &Theme) {
    if retain == 1.0 {
        return;
    }
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let Some(cell) = buffer.cell_mut((x, y)) else {
                continue;
            };
            if cell.modifier.contains(Modifier::REVERSED) {
                let fg = cell.fg;
                cell.fg = cell.bg;
                cell.bg = fg;
                cell.modifier.remove(Modifier::REVERSED);
            }
            let default_fg = if theme.text == Color::Reset {
                Color::Rgb(32, 32, 32)
            } else {
                theme.text
            };
            let default_bg = if theme.bg == Color::Reset {
                Color::Rgb(250, 250, 250)
            } else {
                theme.bg
            };
            let fg = color_rgb(cell.fg, default_fg);
            let bg = color_rgb(cell.bg, default_bg);
            let blend = |f: u8, b: u8| {
                (f64::from(b) + (f64::from(f) - f64::from(b)) * retain).round() as u8
            };
            cell.fg = Color::Rgb(blend(fg.0, bg.0), blend(fg.1, bg.1), blend(fg.2, bg.2));
            cell.modifier.remove(
                Modifier::BOLD | Modifier::DIM | Modifier::SLOW_BLINK | Modifier::RAPID_BLINK,
            );
        }
    }
}
