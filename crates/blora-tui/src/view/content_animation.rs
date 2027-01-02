// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Reversible cell-level appearance and disappearance for the TUI.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use unicode_width::UnicodeWidthStr;

use super::layers::color_rgb;
use super::{SPINNER, Theme};

const INTRO_ROW_DELAY: Duration = Duration::from_millis(16);
const INTRO_LINE_DELAY: Duration = Duration::from_millis(16);
const INTRO_SESSION_OFFSET: Duration = Duration::from_millis(80);

#[derive(Clone, Copy, Debug)]
struct ScreenIntro {
    started: Instant,
}

#[derive(Clone, Copy, Debug)]
struct SessionIntroState {
    started: Instant,
    region: Option<Rect>,
}

/// A session whose transcript rows should reveal in order when it opens.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SessionIntroTarget<'a> {
    pub id: &'a str,
    pub region: Option<Rect>,
}

/// Visible control regions used to stagger the opening intro.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IntroRegions {
    pub sidebar: Option<Rect>,
    pub header: Rect,
    pub transcript: Rect,
    /// Approval, overlay and presence rows sitting between transcript and composer.
    pub middle: Option<Rect>,
    pub composer: Rect,
    pub status: Rect,
    pub hints: Rect,
    pub right_panel: Option<Rect>,
}

impl IntroRegions {
    fn is_empty(&self) -> bool {
        self.sidebar.is_none_or(Rect::is_empty)
            && self.header.is_empty()
            && self.transcript.is_empty()
            && self.middle.is_none_or(Rect::is_empty)
            && self.composer.is_empty()
            && self.status.is_empty()
            && self.hints.is_empty()
            && self.right_panel.is_none_or(Rect::is_empty)
    }
}

#[derive(Clone, Debug)]
struct CellTransition {
    start: Cell,
    target: Cell,
    start_fg: (u8, u8, u8),
    target_fg: (u8, u8, u8),
    start_bg: (u8, u8, u8),
    target_bg: (u8, u8, u8),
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
    screen_intro: Option<ScreenIntro>,
    screen_regions: IntroRegions,
    session_intros: HashMap<String, SessionIntroState>,
    suppress_cell_transitions: bool,
}

impl ContentAnimation {
    /// During live agent streaming every token changes cells; cell-level fades
    /// never settle and force continuous full-screen compositing. Skip them.
    pub(crate) fn set_suppress_cell_transitions(&mut self, suppress: bool) {
        self.suppress_cell_transitions = suppress;
    }
    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.area = None;
        self.raw.clear();
        self.transitions.clear();
        self.target_heads.clear();
        self.old_heads.clear();
        self.reduced_motion_baseline = false;
        self.screen_intro = None;
        self.screen_regions = IntroRegions::default();
        self.session_intros.clear();
    }

    /// Start the staggered opening intro for the whole TUI surface.
    pub(crate) fn start_intro(&mut self, now: Instant) {
        self.screen_intro = Some(ScreenIntro { started: now });
    }

    /// Register the visible control regions used by the opening intro.
    pub(crate) fn set_intro_regions(&mut self, regions: IntroRegions) {
        self.screen_regions = regions;
    }

    /// Track the sessions visible in this frame. Switching to a new session
    /// records its start time so the transcript rows reveal in order.
    pub(crate) fn sync_session_intros(
        &mut self,
        sessions: &[SessionIntroTarget<'_>],
        now: Instant,
        reduce_motion: bool,
    ) {
        if reduce_motion {
            self.session_intros.clear();
            return;
        }
        let mut previous = std::mem::take(&mut self.session_intros);
        for target in sessions {
            if target.id.is_empty() {
                continue;
            }
            if let Some(mut state) = previous.remove(target.id) {
                state.region = target.region;
                self.session_intros.insert(target.id.to_owned(), state);
            } else {
                self.session_intros.insert(
                    target.id.to_owned(),
                    SessionIntroState {
                        started: now,
                        region: target.region,
                    },
                );
            }
        }
    }

    /// Blend a freshly rendered frame against the last raw render. A first
    /// frame establishes a baseline; a running intro fades it in.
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
            self.screen_intro = None;
            self.session_intros.clear();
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
        self.apply_intro(buffer, area, now);
    }

    fn apply_intro(&mut self, buffer: &mut Buffer, area: Rect, now: Instant) {
        let _ = area;
        let mut theme = None;
        if let Some(intro) = self.screen_intro {
            let elapsed = now.saturating_duration_since(intro.started);
            let regions = self.screen_regions;
            if elapsed >= intro_total(regions) {
                self.screen_intro = None;
            } else {
                let intro_theme = theme.get_or_insert_with(Theme::current);
                paint_screen_intro(buffer, regions, elapsed, intro_theme);
            }
        }
        for intro in self.session_intros.values() {
            let elapsed = now.saturating_duration_since(intro.started);
            if let Some(region) = intro.region.filter(|rect| !rect.is_empty())
                && elapsed < intro_duration(region.height as usize)
            {
                let intro_theme = theme.get_or_insert_with(Theme::current);
                reveal_rows(buffer, region, elapsed, intro_theme);
            }
        }
    }

    pub(crate) fn active(&self, now: Instant) -> bool {
        if self.suppress_cell_transitions {
            return false;
        }
        self.screen_intro.is_some_and(|intro| {
            let regions = self.screen_regions;
            now.saturating_duration_since(intro.started) < intro_total(regions)
        }) || self.session_intros.values().any(|intro| {
            let elapsed = now.saturating_duration_since(intro.started);
            match intro.region.filter(|rect| !rect.is_empty()) {
                Some(region) => elapsed < intro_duration(region.height as usize),
                None => elapsed < crate::dialogs::TRANSITION_DURATION,
            }
        }) || self.transitions.values().any(|transition| {
            now >= transition.started
                && now.saturating_duration_since(transition.started)
                    < crate::dialogs::TRANSITION_DURATION
        })
    }
}

/// Full staggered schedule: sidebar -> header -> transcript -> right panel ->
/// middle rows -> composer -> status -> hints. Each slot starts after the
/// previous begins, so controls appear in order.
fn intro_slots(regions: IntroRegions) -> Vec<(Rect, Duration, bool)> {
    let mut slots = Vec::with_capacity(8);
    let mut order = 0u32;
    let mut push = |rect: Rect, stagger_rows: bool| {
        if !rect.is_empty() {
            slots.push((rect, INTRO_ROW_DELAY * order, stagger_rows));
            order += 1;
        }
    };
    if let Some(sidebar) = regions.sidebar {
        push(sidebar, true);
    }
    push(regions.header, false);
    push(regions.transcript, false);
    if let Some(panel) = regions.right_panel {
        push(panel, true);
    }
    if let Some(middle) = regions.middle {
        push(middle, false);
    }
    push(regions.composer, false);
    push(regions.status, false);
    push(regions.hints, false);
    slots
}

fn intro_total(regions: IntroRegions) -> Duration {
    intro_slots(regions)
        .into_iter()
        .map(|(rect, delay, stagger)| {
            let extra = if stagger {
                INTRO_LINE_DELAY * u32::from(rect.height.saturating_sub(1))
            } else {
                Duration::ZERO
            };
            delay + extra + crate::dialogs::TRANSITION_DURATION
        })
        .max()
        .unwrap_or(Duration::ZERO)
}

fn intro_duration(rows: usize) -> Duration {
    let rows = rows.max(1) as u32;
    INTRO_SESSION_OFFSET
        + INTRO_LINE_DELAY * rows.saturating_sub(1)
        + crate::dialogs::TRANSITION_DURATION
}

fn paint_screen_intro(
    buffer: &mut Buffer,
    regions: IntroRegions,
    elapsed: Duration,
    theme: &Theme,
) {
    if regions.is_empty() {
        return;
    }
    for (rect, delay, stagger_rows) in intro_slots(regions) {
        if stagger_rows {
            paint_staggered_region(buffer, rect, elapsed.saturating_sub(delay), theme);
            continue;
        }
        let weight = transition_weight(elapsed, delay);
        if weight <= 0.0 {
            fade_rect(buffer, rect, 0.0, theme);
        } else if weight < 1.0 {
            fade_rect(buffer, rect, weight, theme);
        }
    }
}

fn paint_staggered_region(buffer: &mut Buffer, rect: Rect, elapsed: Duration, theme: &Theme) {
    let area = rect.intersection(buffer.area);
    if area.is_empty() {
        return;
    }
    for row in 0..u16::from(area.height) {
        let delay = INTRO_LINE_DELAY * u32::from(row);
        let weight = transition_weight(elapsed, delay);
        if weight <= 0.0 {
            fade_rect(
                buffer,
                Rect::new(area.x, area.y + row, area.width, 1),
                0.0,
                theme,
            );
        } else if weight < 1.0 {
            fade_rect(
                buffer,
                Rect::new(area.x, area.y + row, area.width, 1),
                weight,
                theme,
            );
        }
    }
}

fn transition_weight(elapsed: Duration, delay: Duration) -> f64 {
    if elapsed <= delay {
        return 0.0;
    }
    let t = (elapsed - delay).as_secs_f64() / crate::dialogs::TRANSITION_DURATION.as_secs_f64();
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn fade_rect(buffer: &mut Buffer, rect: Rect, weight: f64, theme: &Theme) {
    let area = rect.intersection(buffer.area);
    if area.is_empty() {
        return;
    }
    let weight = weight.clamp(0.0, 1.0);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                let bg = resolve_bg(cell.bg, theme);
                let fg = resolve_fg(cell.fg, theme);
                cell.fg = lerp_color(bg, fg, weight);
            }
        }
    }
}

/// Reveal transcript rows one by one from the top of the region.
fn reveal_rows(buffer: &mut Buffer, rect: Rect, elapsed: Duration, theme: &Theme) {
    let area = rect.intersection(buffer.area);
    if area.is_empty() {
        return;
    }
    let available = elapsed.saturating_sub(INTRO_SESSION_OFFSET);
    for row in 0..u16::from(area.height) {
        let y = area.y + row;
        let row_start = INTRO_LINE_DELAY * u32::from(row);
        let weight = transition_weight(available, row_start);
        if weight <= 0.0 {
            fade_rect(buffer, Rect::new(area.x, y, area.width, 1), 0.0, theme);
        } else if weight < 1.0 {
            fade_rect(buffer, Rect::new(area.x, y, area.width, 1), weight, theme);
        }
    }
}

impl ContentAnimation {
    fn advance(&mut self, buffer: &mut Buffer, area: Rect, now: Instant) {
        let cells = buffer.content.len();
        if self.area != Some(area) || self.raw.len() != cells {
            self.area = Some(area);
            self.raw.clone_from(&buffer.content);
            self.transitions.clear();
            return;
        }
        if self.suppress_cell_transitions {
            if !self.transitions.is_empty() {
                self.transitions.clear();
            }
            if self.raw.len() == cells {
                self.raw.clone_from_slice(&buffer.content);
            } else {
                self.raw.clone_from(&buffer.content);
            }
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
                .map(|transition| sample_transition(transition, now))
                .unwrap_or_else(|| old.clone());
            if currently_visible == target {
                buffer.content[index] = target;
                self.transitions.remove(&index);
                continue;
            }

            let transition = CellTransition {
                start_fg: resolve_fg(currently_visible.fg, theme),
                target_fg: resolve_fg(target.fg, theme),
                start_bg: resolve_bg(currently_visible.bg, theme),
                target_bg: resolve_bg(target.bg, theme),
                start: currently_visible,
                target: target.clone(),
                started: now,
            };
            buffer.content[index] = sample_transition(&transition, now);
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
                    buffer.content[index] = sample_transition(transition, now);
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
}

fn sample_transition(transition: &CellTransition, now: Instant) -> Cell {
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
    let (start_fg, target_fg) = if start_blank && !target_blank {
        cell.set_symbol(transition.target.symbol());
        (transition.start_bg, transition.target_fg)
    } else if !start_blank && target_blank {
        cell.set_symbol(transition.start.symbol());
        (transition.start_fg, transition.target_bg)
    } else {
        (transition.start_fg, transition.target_fg)
    };
    cell.fg = lerp_color(start_fg, target_fg, eased);
    cell.bg = lerp_color(transition.start_bg, transition.target_bg, eased);
    cell.modifier = blend_modifiers(transition.start.modifier, transition.target.modifier, eased);
    cell.skip = transition.target.skip;
    cell
}

fn is_blank_cell(cell: &Cell) -> bool {
    cell.symbol().trim().is_empty()
}

fn resolve_fg(color: Color, theme: &Theme) -> (u8, u8, u8) {
    if color != Color::Reset {
        return color_rgb(color, Color::White);
    }
    if theme.text != Color::Reset {
        return color_rgb(theme.text, Color::Rgb(32, 32, 32));
    }
    let (r, g, b) = resolve_bg(Color::Reset, theme);
    let luminance = 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
    if luminance > 140.0 {
        (32, 32, 32)
    } else {
        (240, 240, 240)
    }
}

fn resolve_bg(color: Color, theme: &Theme) -> (u8, u8, u8) {
    if color != Color::Reset {
        return color_rgb(color, Color::Black);
    }
    if theme.bg != Color::Reset {
        return color_rgb(theme.bg, Color::Black);
    }
    crate::theme::terminal_default_bg_rgb()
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

    fn theme_for_buffer() -> Theme {
        Theme::dark()
    }

    #[test]
    fn opening_intro_staggers_controls_in_order() {
        let mut animation = ContentAnimation::default();
        let theme = theme_for_buffer();
        let start = Instant::now();
        let area = Rect::new(0, 0, 24, 8);
        let mut buffer = Buffer::empty(area);
        for y in 0..area.height {
            for x in 0..area.width {
                buffer[(x, y)] = cell("x", theme.text, theme.bg);
            }
        }
        animation.advance(&mut buffer, area, start);
        animation.set_intro_regions(IntroRegions {
            sidebar: Some(Rect::new(0, 0, 6, 8)),
            header: Rect::new(6, 0, 18, 1),
            transcript: Rect::new(6, 1, 18, 5),
            middle: None,
            composer: Rect::new(6, 6, 18, 1),
            status: Rect::new(6, 7, 18, 1),
            hints: Rect::new(6, 8, 18, 0),
            right_panel: None,
        });
        animation.start_intro(start);
        let snapshot = |animation: &mut ContentAnimation, now: Instant| {
            let mut buffer = buffer.clone();
            animation.present_buffer(&mut buffer, area, now, false);
            buffer
        };
        let first = snapshot(&mut animation, start);
        let second = snapshot(
            &mut animation,
            start + INTRO_ROW_DELAY * 2 + crate::dialogs::TRANSITION_DURATION / 2,
        );
        // Sidebar fades first; later controls are still dimmer or invisible.
        assert_ne!(first[(1, 1)].fg, second[(1, 1)].fg);
        assert_eq!(first[(8, 7)].fg, theme.bg);
        assert!(animation.active(start));
        let done = snapshot(
            &mut animation,
            start
                + intro_total(IntroRegions {
                    sidebar: Some(Rect::new(0, 0, 6, 8)),
                    header: Rect::new(6, 0, 18, 1),
                    transcript: Rect::new(6, 1, 18, 5),
                    middle: None,
                    composer: Rect::new(6, 6, 18, 1),
                    status: Rect::new(6, 7, 18, 1),
                    hints: Rect::new(6, 8, 18, 0),
                    right_panel: None,
                }),
        );
        assert_eq!(done[(8, 7)].fg, theme.text);
    }

    #[test]
    fn sidebar_intro_staggers_rows() {
        let mut animation = ContentAnimation::default();
        let theme = theme_for_buffer();
        let start = Instant::now();
        let area = Rect::new(0, 0, 6, 6);
        let mut buffer = Buffer::empty(area);
        for y in 0..area.height {
            for x in 0..area.width {
                buffer[(x, y)] = cell("x", theme.text, theme.bg);
            }
        }
        animation.advance(&mut buffer, area, start);
        animation.set_intro_regions(IntroRegions {
            sidebar: Some(area),
            ..IntroRegions::default()
        });
        animation.start_intro(start);
        let mut middle = buffer.clone();
        animation.present_buffer(
            &mut middle,
            area,
            start + INTRO_LINE_DELAY * 2 + crate::dialogs::TRANSITION_DURATION / 2,
            false,
        );
        // Top rows have begun resolving while lower rows lag at a dimmer weight.
        assert_ne!(middle[(1, 0)].fg, theme.bg);
        assert_ne!(middle[(1, 0)].fg, middle[(1, 5)].fg);
    }

    #[test]
    fn session_intro_reveals_rows_in_order_and_restarts_on_switch() {
        let mut animation = ContentAnimation::default();
        let theme = theme_for_buffer();
        let start = Instant::now();
        let area = Rect::new(0, 0, 8, 4);
        let mut buffer = Buffer::empty(area);
        for y in 0..area.height {
            for x in 0..area.width {
                buffer[(x, y)] = cell("x", theme.text, theme.bg);
            }
        }
        animation.advance(&mut buffer, area, start);
        animation.sync_session_intros(
            &[SessionIntroTarget {
                id: "ses_a",
                region: Some(area),
            }],
            start,
            false,
        );
        let mut first_frame = buffer.clone();
        animation.present_buffer(&mut first_frame, area, start, false);
        assert_eq!(first_frame[(1, 0)].fg, theme.bg);
        assert_eq!(first_frame[(1, 3)].fg, theme.bg);

        let later = start + INTRO_SESSION_OFFSET + INTRO_LINE_DELAY * 2;
        let mut second_frame = buffer.clone();
        animation.present_buffer(&mut second_frame, area, later, false);
        assert_ne!(second_frame[(1, 0)].fg, theme.bg);
        assert_eq!(second_frame[(1, 3)].fg, theme.bg);

        let done_at = start + intro_duration(area.height as usize);
        animation.sync_session_intros(
            &[
                SessionIntroTarget {
                    id: "ses_a",
                    region: Some(area),
                },
                SessionIntroTarget {
                    id: "ses_b",
                    region: Some(area),
                },
            ],
            done_at,
            false,
        );
        let mut switched = buffer.clone();
        animation.present_buffer(&mut switched, area, done_at, false);
        assert_eq!(switched[(1, 0)].fg, theme.bg);
        assert!(animation.active(done_at));
    }

    #[test]
    fn scheme_change_cross_fades_between_explicit_and_reset_backgrounds() {
        let mut animation = ContentAnimation::default();
        let dark = Theme::dark();
        let light = Theme::light();
        let start = Instant::now();
        let area = Rect::new(0, 0, 2, 1);
        let mut baseline = Buffer::empty(area);
        baseline[(0, 0)] = cell(" ", Color::Reset, Color::Reset);
        baseline[(1, 0)] = cell("a", Color::White, dark.bg);
        animation.advance(&mut baseline, area, start);

        let mut at_zero = Buffer::empty(area);
        at_zero[(0, 0)] = cell(" ", Color::Reset, light.bg);
        at_zero[(1, 0)] = cell("a", light.text, light.bg);
        animation.advance(&mut at_zero, area, start);
        assert_eq!(at_zero[(1, 0)].bg, dark.bg);

        let mut mid = Buffer::empty(area);
        mid[(0, 0)] = cell(" ", Color::Reset, light.bg);
        mid[(1, 0)] = cell("a", light.text, light.bg);
        animation.advance(
            &mut mid,
            area,
            start + crate::dialogs::TRANSITION_DURATION / 2,
        );

        let bg_mid = color_rgb(mid[(1, 0)].bg, Color::Black);
        let from_bg = color_rgb(dark.bg, Color::Black);
        let to_bg = color_rgb(light.bg, Color::Black);
        for channel in 0..3 {
            let ch = |c: (u8, u8, u8)| match channel {
                0 => c.0,
                1 => c.1,
                _ => c.2,
            };
            assert!(
                ch(bg_mid) > ch(from_bg).min(ch(to_bg)) && ch(bg_mid) < ch(from_bg).max(ch(to_bg)),
                "channel {channel} mid value {bg_mid:?} should lie strictly between {from_bg:?} and {to_bg:?}"
            );
        }
        assert_ne!(mid[(1, 0)].fg, light.text);

        let mut settled = Buffer::empty(area);
        settled[(0, 0)] = cell(" ", Color::Reset, light.bg);
        settled[(1, 0)] = cell("a", light.text, light.bg);
        animation.advance(
            &mut settled,
            area,
            start + crate::dialogs::TRANSITION_DURATION,
        );
        assert_eq!(settled[(1, 0)].bg, light.bg);
        assert_eq!(settled[(1, 0)].fg, light.text);
    }

    #[test]
    fn intro_is_skipped_under_reduce_motion() {
        let mut animation = ContentAnimation::default();
        let theme = theme_for_buffer();
        let start = Instant::now();
        let area = Rect::new(0, 0, 8, 4);
        let mut buffer = Buffer::empty(area);
        for y in 0..area.height {
            for x in 0..area.width {
                buffer[(x, y)] = cell("x", theme.text, theme.bg);
            }
        }
        animation.set_intro_regions(IntroRegions {
            sidebar: Some(area),
            ..IntroRegions::default()
        });
        animation.start_intro(start);
        animation.sync_session_intros(
            &[SessionIntroTarget {
                id: "ses_a",
                region: Some(area),
            }],
            start,
            true,
        );
        animation.present_buffer(&mut buffer, area, start, true);
        assert!(!animation.active(start));
        assert_eq!(buffer[(1, 0)].fg, theme.text);
        assert_eq!(buffer[(1, 3)].fg, theme.text);
    }

    #[test]
    fn streaming_suppression_skips_cell_transitions_until_disabled() {
        let mut animation = ContentAnimation::default();
        let area = Rect::new(0, 0, 4, 1);
        let theme = theme_for_buffer();
        animation.set_suppress_cell_transitions(true);
        let mut first = Buffer::empty(area);
        first[(0, 0)] = cell("a", theme.text, theme.bg);
        animation.present_buffer(&mut first, area, Instant::now(), false);
        assert!(!animation.active(Instant::now()));
        let later = Instant::now() + Duration::from_millis(16);
        let mut second = Buffer::empty(area);
        second[(0, 0)] = cell("b", theme.text, theme.bg);
        animation.present_buffer(&mut second, area, later, false);
        assert!(animation.transitions.is_empty());
        assert_eq!(second[(0, 0)].symbol(), "b");
        animation.set_suppress_cell_transitions(false);
        assert!(!animation.active(later));
    }
}
