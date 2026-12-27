// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Reversible cell-level appearance and disappearance for the TUI.

use std::collections::HashMap;
use std::time::Instant;

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use unicode_width::UnicodeWidthStr;

use super::layers::color_rgb;
use super::{SPINNER, Theme};

#[derive(Clone, Debug)]
struct CellTransition {
    start: Cell,
    target: Cell,
    started: Instant,
}

/// Tracks the raw rendered surface and blends every changed cell over a
/// short transition. The raw target is retained separately because a Frame's
/// incoming buffer is the previous output of the compositor.
#[derive(Debug, Default)]
pub(crate) struct ContentAnimation {
    area: Option<Rect>,
    raw: Vec<Cell>,
    transitions: HashMap<usize, CellTransition>,
    target_heads: Vec<Option<usize>>,
    old_heads: Vec<Option<usize>>,
    reduced_motion_baseline: bool,
}

impl ContentAnimation {
    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.area = None;
        self.raw.clear();
        self.transitions.clear();
        self.target_heads.clear();
        self.old_heads.clear();
        self.reduced_motion_baseline = false;
    }

    /// Blend a freshly rendered frame against the last raw render. A first
    /// frame establishes a baseline and is displayed immediately.
    pub(crate) fn present(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        now: Instant,
        reduce_motion: bool,
    ) {
        let area = frame.area();
        self.present_buffer(frame.buffer_mut(), area, now, reduce_motion);
    }

    fn present_buffer(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        now: Instant,
        reduce_motion: bool,
    ) {
        if reduce_motion {
            if self.area != Some(area)
                || !self.reduced_motion_baseline
                || self.raw.len() != buffer.content.len()
            {
                self.area = Some(area);
                self.raw.clone_from(&buffer.content);
                self.transitions.clear();
                self.reduced_motion_baseline = true;
            }
            return;
        }
        if self.reduced_motion_baseline {
            self.area = Some(area);
            self.raw.clone_from(&buffer.content);
            self.transitions.clear();
            self.reduced_motion_baseline = false;
            return;
        }
        self.advance(buffer, area, now);
    }

    fn advance(&mut self, buffer: &mut Buffer, area: Rect, now: Instant) {
        let cells = buffer.content.len();
        if self.area != Some(area) || self.raw.len() != cells {
            self.area = Some(area);
            self.raw.clone_from(&buffer.content);
            self.transitions.clear();
            return;
        }
        if self.transitions.is_empty() && self.raw == buffer.content {
            return;
        }
        let width = area.width as usize;
        fill_wide_continuation_heads(&buffer.content, width, &mut self.target_heads);
        fill_wide_continuation_heads(&self.raw, width, &mut self.old_heads);
        let mut theme = None;

        // Compare linearly first so unchanged cells never touch the transition
        // HashMap; on a large screen with a handful of fades this turns an
        // O(cells) hashed pass into a linear slice scan plus O(dirty + active).
        let changed: Vec<usize> = (0..cells)
            .filter(|&index| self.raw[index] != buffer.content[index])
            .collect();
        for &index in &changed {
            if self.target_heads[index].is_some() {
                // A wide glyph's continuation cell is never independently
                // interpolated; it follows the head and stays blank.
                self.transitions.remove(&index);
                self.raw[index].clone_from(&buffer.content[index]);
                continue;
            }
            let target = buffer.content[index].clone();
            let old = std::mem::replace(&mut self.raw[index], target.clone());
            if spinner_step(&old, &target) && self.old_heads[index].is_none() {
                buffer.content[index] = target;
                self.transitions.remove(&index);
                continue;
            }
            if self.transitions.get(&index).is_some_and(|transition| {
                now.saturating_duration_since(transition.started)
                    >= crate::dialogs::TRANSITION_DURATION
            }) {
                buffer.content[index] = target;
                self.transitions.remove(&index);
                continue;
            }

            let theme = theme.get_or_insert_with(Theme::current);
            let currently_visible = self
                .transitions
                .get(&index)
                .map(|transition| sample_transition(transition, now, theme))
                .unwrap_or_else(|| old.clone());
            if currently_visible == target {
                buffer.content[index] = target;
                self.transitions.remove(&index);
                continue;
            }

            let transition = CellTransition {
                start: currently_visible,
                target: target.clone(),
                started: now,
            };
            buffer.content[index] = sample_transition(&transition, now, theme);
            self.transitions.insert(index, transition);
        }

        // Advance already-running transitions on cells whose raw target did not
        // change this frame (binary search in the sorted `changed` list).
        let active_keys: Vec<usize> = self.transitions.keys().copied().collect();
        for index in active_keys {
            if self.target_heads[index].is_some() {
                self.transitions.remove(&index);
                continue;
            }
            if changed.binary_search(&index).is_ok() {
                continue;
            }
            if self.raw[index] != buffer.content[index] {
                // Changed earlier in this frame and already given a transition.
                continue;
            }
            if let Some(transition) = self.transitions.get(&index) {
                if now.saturating_duration_since(transition.started)
                    < crate::dialogs::TRANSITION_DURATION
                {
                    let theme = theme.get_or_insert_with(Theme::current);
                    buffer.content[index] = sample_transition(transition, now, theme);
                } else {
                    buffer.content[index] = transition.target.clone();
                    self.transitions.remove(&index);
                }
            }
        }

        // Mirror the head's background onto wide-glyph continuation cells so
        // a fading glyph never shows a seam between its two cells.
        for (index, head) in self.target_heads.iter().enumerate() {
            if let Some(head) = head {
                buffer.content[index].set_symbol(" ");
                buffer.content[index].fg = Color::Reset;
                buffer.content[index].bg = buffer.content[*head].bg;
                buffer.content[index].modifier = Modifier::empty();
            }
        }
    }

    pub(crate) fn active(&self, now: Instant) -> bool {
        self.transitions.values().any(|transition| {
            now >= transition.started
                && now.saturating_duration_since(transition.started)
                    < crate::dialogs::TRANSITION_DURATION
        })
    }
}

fn sample_transition(transition: &CellTransition, now: Instant, theme: &Theme) -> Cell {
    let elapsed = now.saturating_duration_since(transition.started);
    let t =
        (elapsed.as_secs_f64() / crate::dialogs::TRANSITION_DURATION.as_secs_f64()).clamp(0.0, 1.0);
    if t >= 1.0 {
        return transition.target.clone();
    }
    let eased = t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let start_blank = is_blank_cell(&transition.start);
    let target_blank = is_blank_cell(&transition.target);
    let mut cell = transition.target.clone();
    let (start_fg, target_fg, start_bg, target_bg) = if start_blank && !target_blank {
        // Appearing: the glyph is already in place but starts at the cell's
        // background colour, then resolves to its foreground colour.
        cell.set_symbol(transition.target.symbol());
        let start_bg = resolve_bg(transition.start.bg, theme);
        let start_fg = start_bg;
        let target_bg = resolve_bg(transition.target.bg, theme);
        let target_fg = resolve_fg(transition.target.fg, theme);
        (start_fg, target_fg, start_bg, target_bg)
    } else if !start_blank && target_blank {
        // Disappearing: keep the old glyph while its foreground dissolves
        // into the destination background, then swap to blank at completion.
        cell.set_symbol(transition.start.symbol());
        let start_bg = resolve_bg(transition.start.bg, theme);
        let target_bg = resolve_bg(transition.target.bg, theme);
        let start_fg = resolve_fg(transition.start.fg, theme);
        (start_fg, target_bg, start_bg, target_bg)
    } else {
        let start_bg = resolve_bg(transition.start.bg, theme);
        let target_bg = resolve_bg(transition.target.bg, theme);
        let start_fg = resolve_fg(transition.start.fg, theme);
        let target_fg = resolve_fg(transition.target.fg, theme);
        (start_fg, target_fg, start_bg, target_bg)
    };
    cell.fg = lerp_color(start_fg, target_fg, eased);
    cell.bg = lerp_color(start_bg, target_bg, eased);
    cell.modifier = blend_modifiers(transition.start.modifier, transition.target.modifier, eased);
    cell.skip = transition.target.skip;
    cell
}

fn is_blank_cell(cell: &Cell) -> bool {
    cell.symbol().trim().is_empty()
}

fn resolve_fg(color: Color, theme: &Theme) -> (u8, u8, u8) {
    let fallback = if theme.text == Color::Reset {
        Color::Rgb(32, 32, 32)
    } else {
        theme.text
    };
    color_rgb(color, fallback)
}

fn resolve_bg(color: Color, theme: &Theme) -> (u8, u8, u8) {
    let fallback = if theme.bg == Color::Reset {
        Color::Rgb(250, 250, 250)
    } else {
        theme.bg
    };
    color_rgb(color, fallback)
}

fn lerp_color(from: (u8, u8, u8), to: (u8, u8, u8), alpha: f64) -> Color {
    if alpha <= 0.001 {
        return Color::Rgb(from.0, from.1, from.2);
    }
    if alpha >= 0.999 {
        return Color::Rgb(to.0, to.1, to.2);
    }
    let mix = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * alpha).round() as u8;
    Color::Rgb(mix(from.0, to.0), mix(from.1, to.1), mix(from.2, to.2))
}

fn spinner_step(old: &Cell, new: &Cell) -> bool {
    if old == new {
        return true;
    }
    let old_symbol = old.symbol();
    let new_symbol = new.symbol();
    let is_spinner = |symbol: &str| {
        symbol.chars().count() == 1
            && symbol
                .chars()
                .next()
                .is_some_and(|ch| SPINNER.contains(&ch))
    };
    is_spinner(old_symbol) && is_spinner(new_symbol)
}

fn fill_wide_continuation_heads(cells: &[Cell], width: usize, heads: &mut Vec<Option<usize>>) {
    heads.clear();
    heads.resize(cells.len(), None);
    if width == 0 {
        return;
    }
    for row_start in (0..cells.len()).step_by(width) {
        let row_end = (row_start + width).min(cells.len());
        let mut x = row_start;
        while x < row_end {
            let symbol = cells[x].symbol();
            let w = if symbol.is_ascii() {
                1
            } else {
                UnicodeWidthStr::width(symbol)
            };
            if w > 1 {
                for slot in heads.iter_mut().take((x + w).min(row_end)).skip(x + 1) {
                    *slot = Some(x);
                }
                x += w;
            } else {
                x += 1;
            }
        }
    }
}

fn blend_modifiers(from: Modifier, to: Modifier, alpha: f64) -> Modifier {
    let appearance = Modifier::REVERSED
        | Modifier::BOLD
        | Modifier::DIM
        | Modifier::ITALIC
        | Modifier::UNDERLINED
        | Modifier::CROSSED_OUT
        | Modifier::SLOW_BLINK
        | Modifier::RAPID_BLINK;
    if alpha >= 0.999 {
        to
    } else if alpha <= 0.001 {
        from
    } else if alpha <= 0.5 {
        from - appearance
    } else {
        (to - appearance) | (from & to & appearance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(symbol: &str, fg: Color, bg: Color) -> Cell {
        let mut cell = Cell::default();
        cell.set_symbol(symbol).set_fg(fg).set_bg(bg);
        cell
    }

    #[test]
    fn baseline_shows_immediately_without_transitions() {
        let mut animation = ContentAnimation::default();
        let start = Instant::now();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        buffer[(0, 0)] = cell("a", Color::White, Color::Black);
        let area = buffer.area;
        animation.advance(&mut buffer, area, start);
        assert!(!animation.active(start));
        assert_eq!(buffer[(0, 0)].symbol(), "a");
    }

    #[test]
    fn appearing_character_keeps_target_symbol_and_fades_foreground() {
        let mut animation = ContentAnimation::default();
        let start = Instant::now();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        let area = buffer.area;
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell("A", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        assert_eq!(buffer[(0, 0)].symbol(), "A");
        let first = buffer[(0, 0)].fg;
        buffer[(0, 0)] = cell("A", Color::White, Color::Black);
        animation.advance(
            &mut buffer,
            area,
            start + crate::dialogs::TRANSITION_DURATION / 2,
        );
        let second = buffer[(0, 0)].fg;
        assert_ne!(first, second);
        buffer[(0, 0)] = cell("A", Color::White, Color::Black);
        animation.advance(
            &mut buffer,
            area,
            start + crate::dialogs::TRANSITION_DURATION,
        );
        assert_eq!(buffer[(0, 0)].symbol(), "A");
        assert!(!animation.active(start + crate::dialogs::TRANSITION_DURATION));
    }

    #[test]
    fn disappearing_character_keeps_symbol_until_completion() {
        let mut animation = ContentAnimation::default();
        let start = Instant::now();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        let area = buffer.area;
        buffer[(0, 0)] = cell("A", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell(" ", Color::Reset, Color::Black);
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell(" ", Color::Reset, Color::Black);
        animation.advance(
            &mut buffer,
            area,
            start + crate::dialogs::TRANSITION_DURATION / 2,
        );
        assert_eq!(buffer[(0, 0)].symbol(), "A");
        buffer[(0, 0)] = cell(" ", Color::Reset, Color::Black);
        animation.advance(
            &mut buffer,
            area,
            start + crate::dialogs::TRANSITION_DURATION,
        );
        assert_eq!(buffer[(0, 0)].symbol(), " ");
    }

    #[test]
    fn fast_reversal_starts_from_current_blended_cell() {
        let mut animation = ContentAnimation::default();
        let start = Instant::now();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        let area = buffer.area;
        buffer[(0, 0)] = cell("a", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell("b", Color::Red, Color::Black);
        let mid = start + crate::dialogs::TRANSITION_DURATION / 3;
        animation.advance(&mut buffer, area, mid);
        let blended = buffer[(0, 0)].fg;
        buffer[(0, 0)] = cell("a", Color::White, Color::Black);
        animation.advance(&mut buffer, area, mid);
        assert_eq!(buffer[(0, 0)].fg, blended);
    }

    #[test]
    fn unchanged_raw_continues_progressing_to_completion() {
        let mut animation = ContentAnimation::default();
        let start = Instant::now();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        let area = buffer.area;
        buffer[(0, 0)] = cell("a", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell("a", Color::Red, Color::Black);
        animation.advance(&mut buffer, area, start);
        let first = buffer[(0, 0)].fg;
        buffer[(0, 0)] = cell("a", Color::Red, Color::Black);
        animation.advance(
            &mut buffer,
            area,
            start + crate::dialogs::TRANSITION_DURATION / 2,
        );
        assert_ne!(buffer[(0, 0)].fg, first);
        buffer[(0, 0)] = cell("a", Color::Red, Color::Black);
        animation.advance(
            &mut buffer,
            area,
            start + crate::dialogs::TRANSITION_DURATION,
        );
        assert!(!animation.active(start + crate::dialogs::TRANSITION_DURATION));
        assert!(animation.transitions.is_empty());
    }

    #[test]
    fn spinner_and_reduce_motion_do_not_animate() {
        let mut animation = ContentAnimation::default();
        let start = Instant::now();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        let area = buffer.area;
        buffer[(0, 0)] = cell("✦", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell("✧", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        assert!(animation.transitions.is_empty());

        buffer[(0, 0)] = cell("A", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell("B", Color::White, Color::Black);
        animation.advance(&mut buffer, area, start);
        animation.present_buffer(&mut buffer, area, start, true);
        assert!(animation.transitions.is_empty());
        assert_eq!(buffer[(0, 0)].symbol(), "B");
    }

    #[test]
    fn wide_character_continuation_stays_aligned() {
        let mut animation = ContentAnimation::default();
        let start = Instant::now();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 3, 1));
        let area = buffer.area;
        animation.advance(&mut buffer, area, start);
        buffer[(0, 0)] = cell("中", Color::White, Color::Black);
        buffer[(1, 0)] = Cell::default();
        animation.advance(&mut buffer, area, start);
        assert_eq!(buffer[(0, 0)].symbol(), "中");
        assert_eq!(buffer[(1, 0)].symbol(), " ");
        buffer[(0, 0)] = cell("中", Color::White, Color::Black);
        buffer[(1, 0)] = Cell::default();
        animation.advance(
            &mut buffer,
            area,
            start + crate::dialogs::TRANSITION_DURATION / 2,
        );
        assert_eq!(buffer[(0, 0)].symbol(), "中");
        assert_eq!(buffer[(1, 0)].symbol(), " ");
        assert_eq!(buffer[(1, 0)].bg, buffer[(0, 0)].bg);
    }
}
