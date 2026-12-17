// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Transcript projection formatting, caching, and rendering helpers.

use super::*;
use blora_session::{SessionProjection, TranscriptItem};
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) fn render_transcript(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
    cache: &mut TranscriptCache,
) {
    let inner = inset(area);
    hits.tool_summary_rows =
        crate::conversation::render_transcript(frame, inner, model, theme, cache);
}

/// Whether reasoning blocks are expanded. Toggled by `/reasoning`.
static SHOW_REASONING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Flip reasoning visibility and return the new state.
pub(crate) fn toggle_reasoning() -> bool {
    !SHOW_REASONING.fetch_xor(true, std::sync::atomic::Ordering::Relaxed)
}

fn show_reasoning() -> bool {
    SHOW_REASONING.load(std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TranscriptCacheKey {
    session_id: String,
    sequence: u64,
    live: String,
    width: usize,
    search: String,
    hide_tools: bool,
    message_roles: bool,
    show_reasoning: bool,
    user_message_tint: bool,
    markdown_block_spacing: bool,
    user_label: String,
    theme: Theme,
}

#[derive(Clone, Debug)]
pub(crate) struct ToolSummaryMark {
    line: usize,
    width: usize,
    indices: Vec<usize>,
}

pub(super) struct RenderedTranscript {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) marks: Vec<ToolSummaryMark>,
    pub(super) live_visible: bool,
    pub(super) assistant_blocks: Vec<AssistantBlock>,
}

/// Cached transcript layout. `tick` repaints only the trailing spinner.
#[derive(Default)]
pub(crate) struct TranscriptCache {
    key: Option<TranscriptCacheKey>,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) marks: Vec<ToolSummaryMark>,
    pub(crate) live_visible: bool,
    assistant_blocks: Vec<AssistantBlock>,
    reveal: RevealState,
    rebuilds: u64,
}

impl TranscriptCache {
    #[cfg(test)]
    pub(super) fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    pub(crate) fn ensure(
        &mut self,
        projection: &SessionProjection,
        session_id: &str,
        search: Option<&str>,
        hide_tools: bool,
        message_roles: bool,
        width: usize,
        user_label: &str,
        theme: &Theme,
    ) {
        let sequence = projection.last_sequence;
        let live = projection.live_assistant().unwrap_or("");
        let search_text = search.unwrap_or("");
        let show_reasoning = show_reasoning();
        let user_message_tint = crate::settings::user_message_tint();
        let markdown_block_spacing = crate::settings::markdown_block_spacing();
        let hit = self.key.as_ref().is_some_and(|key| {
            key.session_id == session_id
                && key.sequence == sequence
                && key.live == live
                && key.width == width
                && key.search == search_text
                && key.hide_tools == hide_tools
                && key.message_roles == message_roles
                && key.show_reasoning == show_reasoning
                && key.user_message_tint == user_message_tint
                && key.markdown_block_spacing == markdown_block_spacing
                && key.user_label == user_label
                && key.theme == *theme
        });
        if hit {
            return;
        }
        let rendered = transcript_lines(
            projection,
            search,
            hide_tools,
            message_roles,
            width,
            user_label,
            theme,
        );
        self.lines = rendered.lines;
        self.marks = rendered.marks;
        self.live_visible = rendered.live_visible;
        self.assistant_blocks = rendered.assistant_blocks;
        self.key = Some(TranscriptCacheKey {
            session_id: session_id.to_owned(),
            sequence,
            live: live.to_owned(),
            width,
            search: search_text.to_owned(),
            hide_tools,
            message_roles,
            show_reasoning,
            user_message_tint,
            markdown_block_spacing,
            user_label: user_label.to_owned(),
            theme: *theme,
        });
        self.rebuilds += 1;
    }

    #[cfg(test)]
    pub(crate) fn render_in(
        &mut self,
        frame: &mut Frame<'_>,
        inner: Rect,
        model: &FrameModel<'_>,
        theme: &Theme,
    ) -> Vec<(Rect, Vec<usize>)> {
        self.render_with_reduce_motion(frame, inner, model, theme, model.reduce_motion)
    }

    pub(crate) fn render_with_reduce_motion(
        &mut self,
        frame: &mut Frame<'_>,
        inner: Rect,
        model: &FrameModel<'_>,
        theme: &Theme,
        reduce_motion: bool,
    ) -> Vec<(Rect, Vec<usize>)> {
        let width = inner.width.saturating_sub(2).max(8) as usize;
        let session_id = model
            .projection
            .and_then(|projection| projection.session.as_ref())
            .map(|session| session.id.as_str())
            .unwrap_or_default();
        if let Some(projection) = model.projection {
            self.ensure(
                projection,
                &session_id,
                model.search,
                model.hide_tools,
                model.message_roles,
                width,
                model.user_label,
                theme,
            );
        }
        let show_cached = model.projection.is_some() && !self.lines.is_empty();
        let spinner = show_cached && model.running;
        let line_count = if show_cached {
            self.lines.len() + usize::from(spinner)
        } else {
            0
        };
        let mut visible = if show_cached {
            transcript_window(
                &self.lines,
                spinner.then(|| spinner_line(model.tick, theme)),
                inner.height as usize,
                model.scroll,
            )
        } else {
            welcome_lines(inner.width as usize, inner.height as usize, theme)
        };
        let start_row = if show_cached {
            window_start(line_count, inner.height as usize, model.scroll)
        } else {
            0
        };
        if show_cached {
            let reveal_now = Instant::now();
            self.reveal.advance(
                &session_id,
                &self.assistant_blocks,
                reveal_now,
                reduce_motion,
            );
            if self.reveal.reveal_active(reveal_now) {
                let counts = self.reveal.counts(
                    &session_id,
                    &self.assistant_blocks,
                    reveal_now,
                    reduce_motion,
                );
                for (block_index, count) in counts.into_iter().enumerate() {
                    let Some(block) = self.assistant_blocks.get(block_index) else {
                        break;
                    };
                    if let Some(visible_limit) = count {
                        let visible_start = block.body_start_line.max(start_row);
                        let visible_end = block.end_line.min(start_row + inner.height as usize);
                        let mut remaining = visible_limit;
                        if visible_start > block.body_start_line {
                            let hidden_end = visible_start.min(self.lines.len());
                            for line in &self.lines[block.body_start_line..hidden_end] {
                                remaining = remaining.saturating_sub(line_visible_graphemes(
                                    line,
                                    block.body_column,
                                ));
                            }
                        }
                        for line_index in visible_start..visible_end {
                            if let Some(line) = visible.get_mut(line_index - start_row) {
                                let consumed =
                                    conceal_line_consume(line, block.body_column, remaining);
                                remaining = remaining.saturating_sub(consumed);
                            }
                        }
                    }
                }
            }
        }
        let visible = highlight_selection(visible, inner, model.text_selection, theme);
        frame.render_widget(Paragraph::new(visible).style(theme.base()), inner);
        if show_cached {
            render_transcript_scrollbar(frame, inner, line_count, model.scroll, theme);
            tool_summary_hit_rows(&self.marks, line_count, inner, model.scroll)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn reveal_active(&self, now: Instant) -> bool {
        let _ = now;
        self.reveal.reveal_active(now)
    }
}

pub(crate) fn tool_summary_hit_rows(
    marks: &[ToolSummaryMark],
    line_count: usize,
    rect: Rect,
    scroll: usize,
) -> Vec<(Rect, Vec<usize>)> {
    let height = rect.height as usize;
    if height == 0 || line_count == 0 {
        return Vec::new();
    }
    let start = window_start(line_count, height, scroll);
    let mut rows = Vec::new();
    for mark in marks {
        if mark.line < start {
            continue;
        }
        let visible_row = mark.line - start;
        if visible_row >= height {
            continue;
        }
        let offset = TOOL_SUMMARY_TEXT_OFFSET.min(rect.width);
        let width = u16::try_from(mark.width)
            .unwrap_or(u16::MAX)
            .min(rect.width.saturating_sub(offset));
        if width > 0 {
            rows.push((
                Rect::new(rect.x + offset, rect.y + visible_row as u16, width, 1),
                mark.indices.clone(),
            ));
        }
    }
    rows
}

fn render_transcript_scrollbar(
    frame: &mut Frame<'_>,
    area: Rect,
    total_lines: usize,
    scroll: usize,
    theme: &Theme,
) {
    let height = area.height as usize;
    if height < 3 || area.width < 8 || total_lines <= height {
        return;
    }
    let max_scroll = total_lines - height;
    let clamped_scroll = scroll.min(max_scroll);
    let thumb_len = ((height * height) / total_lines).clamp(1, height);
    let track_span = height.saturating_sub(thumb_len);
    let from_top = max_scroll.saturating_sub(clamped_scroll);
    let thumb_start = if max_scroll == 0 {
        0
    } else {
        (from_top * track_span) / max_scroll
    };
    let bar_x = area.right().saturating_sub(1);
    let thumb_style = if clamped_scroll > 0 {
        theme.fg(theme.sage)
    } else {
        theme.fg(theme.text_dim)
    };
    let track_style = theme.fg(theme.hairline);
    for row in 0..height {
        let is_thumb = row >= thumb_start && row < thumb_start + thumb_len;
        let (glyph, style) = if is_thumb {
            ("┃", thumb_style)
        } else {
            ("│", track_style)
        };
        frame.render_widget(
            Paragraph::new(glyph).style(style),
            Rect::new(bar_x, area.y + row as u16, 1, 1),
        );
    }
    if clamped_scroll > 0 && area.width >= 20 {
        let badge = format!(" ↓ {clamped_scroll}L ");
        let badge_w = u16::try_from(badge.len()).unwrap_or(0);
        if badge_w > 0 && badge_w < area.width.saturating_sub(2) {
            let badge_rect = Rect::new(
                bar_x.saturating_sub(badge_w + 1),
                area.bottom().saturating_sub(1),
                badge_w,
                1,
            );
            frame.render_widget(
                Paragraph::new(badge).style(
                    ratatui::style::Style::default()
                        .fg(theme.amber)
                        .bg(theme.bg_raised)
                        .add_modifier(Modifier::BOLD),
                ),
                badge_rect,
            );
        }
    }
}

const LIVE_REVEAL_MS_PER_GRAPHEME: u64 = 24;

#[derive(Clone, Debug)]
struct RevealEntry {
    started: Instant,
    visible_base: usize,
    total: usize,
    text: String,
    live: bool,
}

impl RevealEntry {
    fn new(started: Instant, visible_base: usize, block: &AssistantBlock) -> Self {
        let total = block_grapheme_count(block);
        Self {
            started,
            visible_base: visible_base.min(total),
            total,
            text: block.text.clone(),
            live: block.live,
        }
    }

    fn target(&self, now: Instant) -> usize {
        let elapsed = now.saturating_duration_since(self.started);
        let steps = elapsed.as_millis() / u128::from(LIVE_REVEAL_MS_PER_GRAPHEME);
        let steps = usize::try_from(steps).unwrap_or(usize::MAX);
        self.visible_base.saturating_add(steps).min(self.total)
    }
}

#[derive(Debug)]
pub(crate) struct RevealState {
    session_id: String,
    entries: HashMap<String, RevealEntry>,
    seen: HashSet<String>,
    baseline_pending: bool,
    reduced_motion_baseline: bool,
}

impl Default for RevealState {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            entries: HashMap::new(),
            seen: HashSet::new(),
            baseline_pending: false,
            reduced_motion_baseline: false,
        }
    }
}

impl RevealState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Prepare reveal tracking for a session. Repeated calls for the same
    /// session preserve in-flight progress; switching sessions starts fresh.
    pub(crate) fn begin(&mut self, session_id: &str) {
        self.begin_at(session_id, Instant::now());
    }

    fn begin_at(&mut self, session_id: &str, now: Instant) {
        if self.session_id == session_id {
            return;
        }
        self.reset_at(session_id, now);
    }

    fn reset_at(&mut self, session_id: &str, _now: Instant) {
        self.entries.clear();
        self.seen.clear();
        self.session_id = session_id.to_owned();
        self.baseline_pending = true;
        self.reduced_motion_baseline = false;
    }

    #[cfg(test)]
    pub(crate) fn reset_session(&mut self, session_id: &str) {
        self.reset_at(session_id, Instant::now());
    }

    pub(crate) fn reset_session_at(&mut self, session_id: &str, now: Instant) {
        self.reset_at(session_id, now);
    }

    pub(crate) fn counts(
        &self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) -> Vec<Option<usize>> {
        if reduce_motion {
            return vec![None; blocks.len()];
        }
        if self.session_id != session_id {
            return vec![None; blocks.len()];
        }
        blocks
            .iter()
            .map(|block| self.visible_count(block, now))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn counts_at(
        &self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) -> Vec<Option<usize>> {
        self.counts(session_id, blocks, now, reduce_motion)
    }

    pub(crate) fn advance(
        &mut self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) {
        if self.session_id != session_id {
            self.reset_at(session_id, now);
        }
        if reduce_motion {
            self.entries.clear();
            self.seen
                .extend(blocks.iter().map(|block| block.key.clone()));
            self.baseline_pending = false;
            self.reduced_motion_baseline = true;
            return;
        }
        if self.reduced_motion_baseline {
            self.reduced_motion_baseline = false;
            self.entries.clear();
            self.seen
                .extend(blocks.iter().map(|block| block.key.clone()));
            for block in blocks.iter().filter(|block| block.live) {
                let total = block_grapheme_count(block);
                if total > 0 {
                    self.entries
                        .insert(block.key.clone(), RevealEntry::new(now, total, block));
                }
            }
            self.baseline_pending = false;
            return;
        }
        if self.baseline_pending {
            self.baseline_pending = false;
            self.seed_baseline(blocks, now);
            return;
        }

        let active_live_keys: HashSet<&str> = blocks
            .iter()
            .filter(|block| block.live)
            .map(|block| block.key.as_str())
            .collect();

        // Completed blocks keep reveal progress from a matching live block, even
        // when the completion event assigns a new stable key.
        for block in blocks.iter().filter(|block| !block.live) {
            let total = block_grapheme_count(block);
            if total == 0 {
                self.entries.remove(&block.key);
                self.seen.insert(block.key.clone());
                continue;
            }
            if let Some(entry) = self.entries.get_mut(&block.key) {
                update_entry(entry, block, now, false);
                self.seen.insert(block.key.clone());
                continue;
            }
            if self.seen.contains(&block.key) {
                continue;
            }
            let donor = self.entries.iter().find_map(|(key, entry)| {
                ((entry.live || key.starts_with("live:"))
                    && !active_live_keys.contains(key.as_str())
                    && text_prefix_compatible(&block.text, &entry.text))
                .then(|| key.clone())
            });
            self.seen.insert(block.key.clone());
            if let Some(donor) = donor {
                if let Some(mut entry) = self.entries.remove(&donor) {
                    update_entry(&mut entry, block, now, false);
                    self.entries.insert(block.key.clone(), entry);
                }
            } else {
                // A newly observed completed block starts revealing from its
                // first grapheme, even when no deltas preceded it. Historical
                // blocks are handled by `seed_baseline` and remain visible.
                self.entries
                    .insert(block.key.clone(), RevealEntry::new(now, 0, block));
            }
        }

        for block in blocks.iter().filter(|block| block.live) {
            let total = block_grapheme_count(block);
            if total == 0 {
                self.seen.insert(block.key.clone());
                self.entries
                    .insert(block.key.clone(), RevealEntry::new(now, 0, block));
                continue;
            }
            if self.seen.insert(block.key.clone()) {
                self.entries
                    .entry(block.key.clone())
                    .or_insert_with(|| RevealEntry::new(now, 0, block));
                if let Some(entry) = self.entries.get_mut(&block.key) {
                    update_entry(entry, block, now, true);
                }
            } else {
                // A previously seen live block may have been fully revealed
                // and dropped from `entries`; recreate it at the current
                // visible prefix so subsequent deltas continue smoothly.
                let mut entry = self
                    .entries
                    .remove(&block.key)
                    .unwrap_or_else(|| RevealEntry::new(now, total.saturating_sub(1), block));
                update_entry(&mut entry, block, now, true);
                self.entries.insert(block.key.clone(), entry);
            }
        }

        self.entries.retain(|key, entry| {
            let Some(block) = blocks.iter().find(|block| &block.key == key) else {
                return false;
            };
            if block.live {
                return true;
            }
            if entry.target(now) >= entry.total {
                self.seen.insert(key.clone());
                return false;
            }
            true
        });
    }

    fn seed_baseline(&mut self, blocks: &[AssistantBlock], now: Instant) {
        for block in blocks {
            self.seen.insert(block.key.clone());
            if block.live && block_grapheme_count(block) > 0 {
                self.entries
                    .insert(block.key.clone(), RevealEntry::new(now, 0, block));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn reset_and_advance(
        &mut self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) {
        if self.session_id != session_id {
            self.reset_at(session_id, now);
        }
        self.advance(session_id, blocks, now, reduce_motion);
    }

    pub(crate) fn reveal_active(&self, now: Instant) -> bool {
        self.entries
            .values()
            .any(|entry| entry.target(now) < entry.total)
    }

    pub(crate) fn rebase_at(
        &mut self,
        session_id: &str,
        blocks: &[AssistantBlock],
        live_started: Option<Instant>,
        reduce_motion: bool,
    ) {
        if self.session_id != session_id {
            self.reset_at(session_id, live_started.unwrap_or_else(Instant::now));
        }
        self.entries.clear();
        self.seen.clear();
        self.baseline_pending = false;
        self.reduced_motion_baseline = reduce_motion;
        for block in blocks {
            self.seen.insert(block.key.clone());
            if !reduce_motion
                && block.live
                && let Some(started) = live_started
                && block_grapheme_count(block) > 0
            {
                self.entries
                    .insert(block.key.clone(), RevealEntry::new(started, 0, block));
            }
        }
    }

    pub(crate) fn reveal_active_for(&self, session_id: &str, now: Instant) -> bool {
        self.session_id == session_id && self.reveal_active(now)
    }

    fn visible_count(&self, block: &AssistantBlock, now: Instant) -> Option<usize> {
        let total = block_grapheme_count(block);
        if total == 0 {
            return None;
        }
        let Some(entry) = self.entries.get(&block.key) else {
            return (block.live && !self.seen.contains(&block.key)).then_some(0);
        };
        let visible = entry.target(now).min(total);
        (visible < total).then_some(visible)
    }

    #[cfg(test)]
    pub(crate) fn synthetic_started(&mut self, key: &str, now: Instant, total: usize, text: &str) {
        self.entries.insert(
            key.to_owned(),
            RevealEntry {
                started: now,
                visible_base: 0,
                total,
                text: text.to_owned(),
                live: false,
            },
        );
    }
}

fn update_entry(entry: &mut RevealEntry, block: &AssistantBlock, now: Instant, live: bool) {
    let total = block_grapheme_count(block);
    if block.text == entry.text {
        entry.total = total;
        entry.live = live;
        entry.visible_base = entry.visible_base.min(total);
        return;
    }
    if block.text.starts_with(&entry.text) {
        let was_caught_up = entry.target(now) >= entry.total;
        if was_caught_up {
            entry.started = now;
            entry.visible_base = entry.total.min(total);
        }
        entry.text.clone_from(&block.text);
        entry.total = total;
        entry.live = live;
        entry.visible_base = entry.visible_base.min(total);
    } else if entry.text.starts_with(&block.text) {
        entry.text.clone_from(&block.text);
        entry.total = total;
        entry.live = live;
        entry.visible_base = entry.visible_base.min(total);
    } else {
        entry.started = now;
        entry.visible_base = 0;
        entry.total = total;
        entry.text.clone_from(&block.text);
        entry.live = live;
    }
}

fn block_grapheme_count(block: &AssistantBlock) -> usize {
    block.text.graphemes(true).count()
}

fn text_prefix_compatible(left: &str, right: &str) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn body_span(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn count_body_graphemes(units: &[(String, usize)]) -> usize {
    units.iter().filter(|(_, width)| *width > 0).count()
}

#[derive(Clone, Debug)]
pub(crate) struct AssistantBlock {
    pub(crate) start_line: usize,
    pub(crate) body_start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) text: String,
    pub(crate) key: String,
    pub(crate) live: bool,
    pub(crate) body_column: usize,
}

fn conceal_line(line: &mut Line<'static>, body_column: usize, visible: &mut usize) {
    let mut column = 0usize;
    let mut rebuilt = Vec::new();
    for span in &line.spans {
        let mut next = String::new();
        for grapheme in span.content.graphemes(true) {
            let width = grapheme.width();
            if column >= body_column {
                if width == 0 {
                    next.push_str(grapheme);
                    continue;
                }
                if *visible > 0 {
                    next.push_str(grapheme);
                    *visible -= 1;
                } else {
                    next.push_str(&" ".repeat(width));
                }
            } else if column + width <= body_column {
                next.push_str(grapheme);
            } else {
                // A grapheme that crosses the rail/text boundary is treated as
                // body content so it can never leak before its reveal time.
                if width == 0 {
                    next.push_str(grapheme);
                } else if *visible > 0 {
                    next.push_str(grapheme);
                    *visible -= 1;
                } else {
                    next.push_str(&" ".repeat(width));
                }
            }
            column += width;
        }
        rebuilt.push(Span::styled(next, span.style));
    }
    line.spans = rebuilt;
}

pub(crate) fn conceal_line_consume(
    line: &mut Line<'static>,
    body_column: usize,
    visible_graphemes: usize,
) -> usize {
    let available = line_body_grapheme_count(line, body_column);
    let consumed = available.min(visible_graphemes);
    let mut remaining = visible_graphemes;
    conceal_line(line, body_column, &mut remaining);
    consumed
}

fn line_body_units(line: &Line<'static>, body_column: usize) -> Vec<(String, usize)> {
    let text = body_span(line);
    let mut column = 0usize;
    let mut units = Vec::new();
    for grapheme in text.graphemes(true) {
        let width = grapheme.width();
        if column >= body_column || column + width > body_column {
            units.push((grapheme.to_owned(), width));
        }
        column += width;
    }
    units
}

fn line_body_grapheme_count(line: &Line<'static>, body_column: usize) -> usize {
    count_body_graphemes(&line_body_units(line, body_column))
}

pub(crate) fn line_visible_graphemes(line: &Line<'static>, body_column: usize) -> usize {
    line_body_grapheme_count(line, body_column)
}

pub(crate) fn welcome_lines(width: usize, height: usize, theme: &Theme) -> Vec<Line<'static>> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let compact = width < 52 || height < 11;
    if compact {
        let mut lines = vec![
            Line::from(Span::styled(ellipsize("✦ Blora", width), theme.rose_bold())),
            Line::from(Span::styled(
                ellipsize(&i18n::tr("canvas.start", "输入消息开始，/ 查看命令"), width),
                theme.dim(),
            )),
        ];
        if width >= 40 && height >= 7 {
            lines.insert(
                1,
                Line::from(Span::styled(
                    ellipsize(
                        &i18n::tr("canvas.tagline", "本地优先 · 编程 · 工作 · 智能体"),
                        width,
                    ),
                    theme.mute(),
                )),
            );
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                ellipsize(
                    &i18n::tr("canvas.shortcuts", "Ctrl+N 新建会话 · ↑/↓ 输入历史"),
                    width,
                ),
                theme.mute(),
            )));
            lines.insert(0, Line::default());
        }
        lines.truncate(height);
        return lines;
    }

    // Liquid empty state: an accent droplet, the name, a tagline and the
    // shortcuts as keycaps, all centered on the sheet.
    let center = |spans: Vec<Span<'static>>| {
        let used: usize = spans.iter().map(|span| span.content.width()).sum();
        let mut line = vec![Span::raw(" ".repeat(width.saturating_sub(used) / 2))];
        line.extend(spans);
        Line::from(line)
    };
    let droplet = Style::default()
        .fg(theme.on_accent)
        .bg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let cap = theme.fg(theme.accent);
    let keycap = |key: &str, label: &str| {
        vec![
            Span::styled(
                format!(" {key} "),
                theme
                    .fg(theme.text)
                    .bg(theme.bg_raised)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {label}"), theme.dim()),
        ]
    };
    let mut shortcuts = Vec::new();
    for (index, (key, label)) in [
        ("Enter", "发送"),
        ("/", "命令"),
        ("@", "文件"),
        ("Ctrl+N", "新会话"),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            shortcuts.push(Span::raw("   "));
        }
        shortcuts.extend(keycap(key, label));
    }
    let mut lines = vec![
        center(vec![
            Span::styled("▐", cap),
            Span::styled(" ✦ ", droplet),
            Span::styled("▌", cap),
        ]),
        Line::default(),
        center(vec![Span::styled(
            "Blora",
            theme.fg(theme.text).add_modifier(Modifier::BOLD),
        )]),
        center(vec![Span::styled(
            i18n::tr("canvas.tagline", "本地优先 · 编程 · 工作 · 智能体"),
            theme.dim(),
        )]),
        Line::default(),
        center(shortcuts),
    ];
    if !theme.painted() {
        lines.remove(0);
    }
    let top = height.saturating_sub(lines.len()) / 3;
    let mut out = vec![Line::default(); top];
    out.extend(lines);
    out.truncate(height);
    out
}

pub(crate) fn composer_placeholder(imagine: bool, running: bool, width: usize) -> String {
    let (key, fallback) = if running {
        ("composer.queued", "输入补充，Enter 排队发送")
    } else if imagine {
        ("composer.imagine", "描述画面，或输入 / 命令")
    } else if width < 30 {
        ("composer.compact", "输入消息 / 命令")
    } else {
        ("composer.message", "输入消息，或 / 查看命令")
    };
    ellipsize(&i18n::tr(key, fallback), width)
}

pub(super) fn workspace_status(workspace: &Path, status: &str, width: usize) -> String {
    let label = if status.is_empty() {
        workspace
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| workspace.display().to_string())
    } else {
        status.to_owned()
    };
    ellipsize(&label, width)
}

/// Imagine sessions list saved files instead of a coding transcript.
fn imagine_lines(
    projection: &SessionProjection,
    width: usize,
    theme: &Theme,
) -> RenderedTranscript {
    let mut out = vec![Line::from(Span::styled(
        "已生成",
        theme.fg(theme.text).add_modifier(Modifier::BOLD),
    ))];
    let mut prompt = String::new();
    let mut any = false;
    for item in &projection.transcript {
        match item {
            TranscriptItem::User { text, .. } => {
                prompt = text.lines().next().unwrap_or("").trim().to_owned();
            }
            TranscriptItem::Tool { status, output, .. } => {
                let output = output.as_deref().unwrap_or("");
                let mut images = Vec::new();
                for line in output.lines() {
                    if let Some(path) = image_path_token(line) {
                        images.push((path.to_owned(), line.trim().to_owned()));
                    }
                }
                if !images.is_empty() {
                    any = true;
                    for (path, line) in images {
                        out.push(Line::default());
                        let caption = if prompt.is_empty() {
                            path
                        } else {
                            prompt.clone()
                        };
                        for wrapped in wrap_text(&caption, width.saturating_sub(2).max(8)) {
                            out.push(Line::from(Span::styled(wrapped, theme.fg(theme.text))));
                        }
                        for wrapped in wrap_text(&line, width.saturating_sub(2).max(8)) {
                            out.push(Line::from(Span::styled(wrapped, theme.mute())));
                        }
                    }
                } else if (status == "failed" || status == "error")
                    && !output.contains("missing string field path")
                {
                    any = true;
                    let message = if output.trim().is_empty() {
                        "生成失败".to_owned()
                    } else {
                        output.trim().to_owned()
                    };
                    out.push(Line::default());
                    for wrapped in wrap_text(&message, width.saturating_sub(2).max(8))
                        .into_iter()
                        .take(4)
                    {
                        out.push(Line::from(Span::styled(wrapped, theme.fg(theme.rust))));
                    }
                }
            }
            _ => {}
        }
    }
    if !any {
        out.push(Line::default());
        out.push(Line::from(Span::styled(
            "还没有图片。在下面描述画面。",
            theme.mute(),
        )));
    }
    RenderedTranscript {
        lines: out,
        marks: Vec::new(),
        live_visible: false,
        assistant_blocks: Vec::new(),
    }
}

fn image_path_token(line: &str) -> Option<&str> {
    let start = line.find(".blora/images/")?;
    let rest = &line[start..];
    let end = rest
        .find(|ch: char| ch.is_whitespace())
        .unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches(|ch: char| matches!(ch, ',' | ')' | ']' | '.')))
}

/// Whether a `System` transcript summary reports a failure. Covers the
/// `run failed:` / `task failed:` prefixes emitted by replay projection and
/// the free-form error wording that survives in `error` fields.
pub(crate) fn is_error_summary(summary: &str) -> bool {
    if summary.starts_with("run failed:")
        || summary.starts_with("task failed:")
        || summary.starts_with("subagent failed")
    {
        return true;
    }
    let lower = summary.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("failed")
        || lower.contains("http 4")
        || lower.contains("http 5")
        || summary.contains("错误")
        || summary.contains("失败")
        || summary.contains("报错")
        || summary.contains("超时")
        || summary.contains("被拒绝")
        || summary.contains("无权限")
        || summary.starts_with("拒绝访问")
}

/// Reasoning and tool calls form one collapsible block so each round of
/// thinking and tool use costs a single transcript line.
fn is_activity(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::Tool { .. } | TranscriptItem::Reasoning { .. }
    )
}

fn push_activity_group(
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<ToolSummaryMark>,
    group: &[(usize, &TranscriptItem)],
    show_reasoning: bool,
    width: usize,
    theme: &Theme,
) {
    let tools = group
        .iter()
        .filter(|(_, item)| matches!(item, TranscriptItem::Tool { .. }))
        .copied()
        .collect::<Vec<_>>();
    let reasoning = group
        .iter()
        .filter_map(|(_, item)| match item {
            TranscriptItem::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let words = reasoning
        .iter()
        .map(|text| text.chars().filter(|ch| !ch.is_whitespace()).count())
        .sum::<usize>();

    if show_reasoning {
        for (index, text) in reasoning.iter().enumerate() {
            if index > 0 {
                out.push(Line::default());
            }
            push_expanded_reasoning(out, text, width, theme);
        }
        if !tools.is_empty() {
            if !reasoning.is_empty() && !out.is_empty() {
                out.push(Line::default());
            }
            push_tool_summary(out, marks, &tools, None, theme);
        }
        return;
    }

    if tools.is_empty() {
        out.push(Line::from(vec![Span::styled(
            format!(
                "  ◇ {} · {words} {}",
                crate::i18n::tr("reasoning.label", "思考过程"),
                crate::i18n::tr("reasoning.chars", "字"),
            ),
            theme.fg(theme.text_dim).add_modifier(Modifier::ITALIC),
        )]));
        return;
    }

    push_tool_summary(out, marks, &tools, Some(words), theme);
}

fn push_expanded_reasoning(out: &mut Vec<Line<'static>>, text: &str, width: usize, theme: &Theme) {
    out.push(Line::from(vec![Span::styled(
        format!("  {}", crate::i18n::tr("reasoning.label", "思考过程")),
        theme.mute().add_modifier(Modifier::ITALIC),
    )]));
    let body_width = width.saturating_sub(4).max(8);
    for line in wrap_text(text, body_width) {
        out.push(Line::from(vec![
            Span::styled("  │ ", theme.mute()),
            Span::styled(line, theme.mute().add_modifier(Modifier::ITALIC)),
        ]));
    }
}

fn push_tool_summary(
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<ToolSummaryMark>,
    group: &[(usize, &TranscriptItem)],
    reasoning_words: Option<usize>,
    theme: &Theme,
) {
    let items = group.iter().map(|(_, item)| *item).collect::<Vec<_>>();
    let mut summary = blora_session::summarize_tool_run(&items, false);
    if let Some(words) = reasoning_words.filter(|words| *words > 0) {
        let body = summary.trim_end_matches('。');
        summary = format!(
            "{body}，{} {words} {}。",
            crate::i18n::tr("reasoning.label", "思考过程"),
            crate::i18n::tr("reasoning.chars", "字"),
        );
    }
    let failed = group.iter().any(|(_, item)| {
        matches!(item, TranscriptItem::Tool { status, .. } if status == "failed" || status == "error")
    });
    let running = group.iter().any(|(_, item)| {
        matches!(item, TranscriptItem::Tool { status, .. } if status == "running" || status == "requested")
    });
    let (icon, color) = if failed {
        ("✕ ", theme.rust)
    } else if running {
        ("⋯ ", theme.amber)
    } else {
        ("✓ ", theme.sage)
    };
    marks.push(ToolSummaryMark {
        line: out.len(),
        width: summary.width(),
        indices: group.iter().map(|(item_index, _)| *item_index).collect(),
    });
    let chip = theme.bg_raised;
    let cap = if theme.painted() { "▐" } else { " " };
    let end_cap = if theme.painted() { "▌" } else { " " };
    out.push(Line::from(vec![
        Span::styled(cap, theme.fg(chip)),
        Span::styled(icon, theme.fg(color).bg(chip)),
        Span::styled(summary, theme.fg(theme.text_dim).bg(chip)),
        Span::styled(" ", theme.fg(theme.text).bg(chip)),
        Span::styled(end_cap, theme.fg(chip)),
    ]));
}

pub(super) fn transcript_lines(
    projection: &SessionProjection,
    search: Option<&str>,
    hide_tools: bool,
    message_roles: bool,
    width: usize,
    user_label: &str,
    theme: &Theme,
) -> RenderedTranscript {
    if projection
        .session
        .as_ref()
        .is_some_and(|session| session.mode == Mode::Imagine)
    {
        return imagine_lines(projection, width, theme);
    }
    let needle = search.map(str::to_lowercase);
    let show_reasoning = show_reasoning();
    let mut out = Vec::new();
    let mut marks = Vec::new();
    let mut assistant_blocks = Vec::new();
    let visible: Vec<(usize, &TranscriptItem)> = projection
        .transcript
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            !(hide_tools && matches!(item, TranscriptItem::Tool { .. }))
                && item_matches(item, needle.as_deref())
        })
        .collect();
    let mut index = 0usize;
    while index < visible.len() {
        if !out.is_empty() {
            out.push(Line::default());
        }
        if is_activity(visible[index].1) {
            let start = index;
            index += 1;
            while index < visible.len() && is_activity(visible[index].1) {
                index += 1;
            }
            push_activity_group(
                &mut out,
                &mut marks,
                &visible[start..index],
                show_reasoning,
                width,
                theme,
            );
            continue;
        }
        let item = visible[index].1;
        index += 1;
        match item {
            TranscriptItem::User { text, .. } => {
                let label = if user_label.trim().is_empty() {
                    "you"
                } else {
                    user_label
                };
                push_block(
                    &mut out,
                    label,
                    theme.rose,
                    text,
                    width,
                    needle.as_deref(),
                    message_roles,
                    theme,
                );
            }
            TranscriptItem::Assistant { text, event_id } => {
                let start_line = out.len();
                push_block(
                    &mut out,
                    "Blora",
                    theme.sage,
                    text,
                    width,
                    needle.as_deref(),
                    message_roles,
                    theme,
                );
                assistant_blocks.push(AssistantBlock {
                    start_line,
                    body_start_line: assistant_body_start_line(start_line, message_roles),
                    end_line: out.len(),
                    text: text.clone(),
                    key: format!("assistant:{event_id}"),
                    live: false,
                    body_column: assistant_body_column(width),
                });
            }
            TranscriptItem::Tool { .. } => {
                // Tool runs and reasoning are rendered together by the
                // activity group above.
            }
            TranscriptItem::System { summary, .. } => {
                if !summary.starts_with("checkpoint.") && !summary.starts_with("approval required:")
                {
                    // Request failures are red and wrapped: the full error
                    // stays visible (and drag-selectable for copying) instead
                    // of being clipped to a single muted line.
                    let error = is_error_summary(summary);
                    let body_width = width.saturating_sub(2).max(8);
                    for line in wrap_text(summary, body_width) {
                        if error {
                            out.push(Line::from(vec![
                                Span::styled("  ", theme.fg(theme.rust)),
                                Span::styled(line, theme.fg(theme.rust)),
                            ]));
                        } else {
                            out.push(Line::from(vec![
                                Span::styled("  ", theme.mute()),
                                Span::styled(line, theme.mute().add_modifier(Modifier::ITALIC)),
                            ]));
                        }
                    }
                }
            }
            TranscriptItem::Reasoning { .. } => {
                // Folded into the activity group above.
            }
            TranscriptItem::Question {
                question,
                options,
                answer,
                status,
                ..
            } => {
                let accent = if status == "pending" {
                    theme.amber
                } else {
                    theme.text_dim
                };
                out.push(Line::from(vec![
                    Span::styled("┃ ", theme.fg(accent)),
                    Span::styled(
                        crate::i18n::tr("question.label", "Blora 提问"),
                        theme.fg(accent).add_modifier(Modifier::BOLD),
                    ),
                ]));
                let body_width = width.saturating_sub(2).max(8);
                for line in wrap_text(question, body_width) {
                    out.push(Line::from(vec![
                        Span::styled("  ", theme.mute()),
                        Span::styled(line, theme.fg(theme.text)),
                    ]));
                }
                if status == "pending" {
                    for (index, option) in options.iter().enumerate() {
                        out.push(Line::from(vec![Span::styled(
                            format!("  {}. {option}", index + 1),
                            theme.fg(theme.text_dim),
                        )]));
                    }
                }
                match (status.as_str(), answer) {
                    (_, Some(answer)) => out.push(Line::from(vec![
                        Span::styled("  → ", theme.fg(theme.sage)),
                        Span::styled(answer.clone(), theme.fg(theme.sage)),
                    ])),
                    ("dismissed", None) => out.push(Line::from(vec![Span::styled(
                        format!("  {}", crate::i18n::tr("question.dismissed", "已跳过")),
                        theme.mute(),
                    )])),
                    _ => {}
                }
            }
            TranscriptItem::Ui { document, event_id } => {
                let start_line = out.len();
                push_block(
                    &mut out,
                    "Blora",
                    theme.sage,
                    &blora_ui_protocol::plain_text(document),
                    width,
                    needle.as_deref(),
                    message_roles,
                    theme,
                );
                assistant_blocks.push(AssistantBlock {
                    start_line,
                    body_start_line: assistant_body_start_line(start_line, message_roles),
                    end_line: out.len(),
                    text: blora_ui_protocol::plain_text(document),
                    key: format!("ui:{event_id}"),
                    live: false,
                    body_column: assistant_body_column(width),
                });
            }
            TranscriptItem::Routing {
                from_provider,
                to_provider,
                from_model,
                to_model,
                at,
                ..
            } => {
                let when = blora_session::relative_zh(*at, chrono::Utc::now());
                let from_p = from_provider.as_deref().map(pretty_route_id);
                let to_p = pretty_route_id(to_provider);
                let body = blora_session::format_routing_switch(
                    from_p.as_deref(),
                    &to_p,
                    from_model.as_deref(),
                    to_model,
                );
                out.push(Line::from(vec![
                    Span::styled("┃ ", theme.fg(theme.amber)),
                    Span::styled(when, theme.fg(theme.amber)),
                ]));
                let body_width = width.saturating_sub(2).max(8);
                for line in wrap_text(&body, body_width) {
                    out.push(Line::from(vec![
                        Span::styled("  ", theme.mute()),
                        Span::styled(line, theme.fg(theme.text_dim)),
                    ]));
                }
            }
        }
    }
    let mut live_visible = false;
    let session_key = projection
        .session
        .as_ref()
        .map(|session| session.id.to_string())
        .unwrap_or_default();
    if let Some(live) = projection.live_assistant() {
        let show = match needle.as_deref() {
            None => true,
            Some(needle) => live.to_lowercase().contains(needle),
        };
        if show {
            live_visible = true;
            if !out.is_empty() {
                out.push(Line::default());
            }
            let start_line = out.len();
            push_block(
                &mut out,
                "blora",
                theme.sage,
                live,
                width,
                needle.as_deref(),
                message_roles,
                theme,
            );
            assistant_blocks.push(AssistantBlock {
                start_line,
                body_start_line: assistant_body_start_line(start_line, message_roles),
                end_line: out.len(),
                text: live.to_owned(),
                key: format!("live:{session_key}"),
                live: true,
                body_column: assistant_body_column(width),
            });
        }
    }
    RenderedTranscript {
        lines: out,
        marks,
        live_visible,
        assistant_blocks,
    }
}

pub(crate) fn spinner_line(tick: u64, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled("  ", theme.mute()),
        Span::styled(spinner(tick).to_string(), theme.rose_bold()),
    ])
}

/// Keep the latest lines in view. `scroll` is how many lines above the bottom
/// to reveal; 0 always shows the newest message.
pub(crate) fn highlight_selection(
    lines: Vec<Line<'static>>,
    rect: Rect,
    selection: Option<Selection>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let Some(selection) = selection else {
        return lines;
    };
    let start_row = selection.start.1.min(selection.end.1);
    let end_row = selection.start.1.max(selection.end.1);
    lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let row = rect.y.saturating_add(index as u16);
            if row < start_row || row > end_row {
                return line;
            }
            let start_col = if row == start_row {
                if selection.start.1 <= selection.end.1 {
                    selection.start.0
                } else {
                    selection.end.0
                }
            } else {
                rect.x
            };
            let end_col = if row == end_row {
                if selection.start.1 <= selection.end.1 {
                    selection.end.0
                } else {
                    selection.start.0
                }
            } else {
                rect.right()
            };
            let from = start_col.saturating_sub(rect.x) as usize;
            let to = end_col.saturating_sub(rect.x) as usize;
            let text = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            // Same cell-width slice as copy (selection::slice_by_cells):
            // columns are terminal cells, so a CJK char counts as two.
            let (before, inside, after) = crate::selection::slice_by_cells(&text, from, to);
            let mut spans = Vec::new();
            if !before.is_empty() {
                spans.push(Span::styled(before, theme.base()));
            }
            if !inside.is_empty() {
                spans.push(Span::styled(
                    inside,
                    theme
                        .fg(theme.bg)
                        .bg(theme.sage)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if !after.is_empty() {
                spans.push(Span::styled(after, theme.base()));
            }
            Line::from(spans)
        })
        .collect()
}

fn item_matches(item: &TranscriptItem, needle: Option<&str>) -> bool {
    let Some(needle) = needle else {
        return true;
    };
    match item {
        TranscriptItem::User { text, .. } | TranscriptItem::Assistant { text, .. } => {
            text.to_lowercase().contains(needle)
        }
        TranscriptItem::Tool {
            name,
            arguments,
            output,
            ..
        } => {
            name.to_ascii_lowercase().contains(needle)
                || arguments
                    .as_deref()
                    .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
                || output
                    .as_deref()
                    .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
        }
        TranscriptItem::System { summary, .. } => summary.to_lowercase().contains(needle),
        TranscriptItem::Reasoning { text, .. } => text.to_lowercase().contains(needle),
        TranscriptItem::Question {
            question, answer, ..
        } => {
            question.to_ascii_lowercase().contains(needle)
                || answer
                    .as_deref()
                    .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
        }
        TranscriptItem::Ui { document, .. } => blora_ui_protocol::plain_text(document)
            .to_ascii_lowercase()
            .contains(needle),
        TranscriptItem::Routing {
            to_provider,
            to_model,
            from_provider,
            from_model,
            ..
        } => {
            to_provider.to_ascii_lowercase().contains(needle)
                || to_model.to_ascii_lowercase().contains(needle)
                || from_provider
                    .as_deref()
                    .is_some_and(|value| value.to_ascii_lowercase().contains(needle))
                || from_model
                    .as_deref()
                    .is_some_and(|value| value.to_ascii_lowercase().contains(needle))
        }
    }
}

fn window_start(total: usize, height: usize, scroll: usize) -> usize {
    if height == 0 || total <= height {
        return 0;
    }
    let max_scroll = total - height;
    let from_bottom = scroll.min(max_scroll);
    total - height - from_bottom
}

pub(crate) fn transcript_window(
    lines: &[Line<'static>],
    spinner: Option<Line<'static>>,
    height: usize,
    scroll: usize,
) -> Vec<Line<'static>> {
    if height == 0 {
        return Vec::new();
    }
    let total = lines.len() + usize::from(spinner.is_some());
    if total == 0 {
        return Vec::new();
    }
    let start = window_start(total, height, scroll);
    let mut visible = Vec::new();
    if start < lines.len() {
        let end = (start + height).min(lines.len());
        visible.extend(lines[start..end].iter().cloned());
    }
    if let Some(spinner) = spinner
        && visible.len() < height
        && start + visible.len() < total
    {
        visible.push(spinner);
    }
    visible
}

/// Plain text for rendered transcript rows, in the exact wrapped shape the
/// screen shows. Drag-selection copy builds its rows from these lines so a
/// wrapped `run failed: …` request error copies in full.
pub(crate) fn plain_transcript_lines(lines: &[Line<'static>]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn push_block(
    out: &mut Vec<Line<'static>>,
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) {
    out.extend(role_block_lines(
        role,
        accent,
        text,
        width,
        needle,
        message_roles,
        theme,
    ));
}

/// Column where a tool-summary chip's text starts (after `▐✓ `).
pub(super) const TOOL_SUMMARY_TEXT_OFFSET: u16 = 3;

/// A chat message rendered in the transcript.
/// When `message_roles` is enabled, both user (`● <role>`) and Blora (`✦ Blora`)
/// render their role header and `│ ` rail; when `user_message_tint` is enabled,
/// user blocks also receive a subtle full-width background tint (and a compact `>`
/// prompt when `message_roles` is off).
pub(crate) fn role_block_lines(
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let user = accent == theme.rose;
    if user {
        let tint = crate::settings::user_message_tint();
        let bg = tint.then(|| theme.user_message_bg());
        let pad_style = match bg {
            Some(bg) => Style::default().bg(bg),
            None => Style::default(),
        };
        let finish_line = |mut spans: Vec<Span<'static>>| -> Line<'static> {
            if let Some(bg) = bg {
                for s in &mut spans {
                    if s.style.bg.is_none() {
                        s.style = s.style.bg(bg);
                    }
                }
                let used: usize = spans.iter().map(|s| s.content.width()).sum();
                if width > used {
                    spans.push(Span::styled(" ".repeat(width - used), pad_style));
                }
                Line::from(spans).style(pad_style)
            } else {
                Line::from(spans)
            }
        };

        let mut lines = Vec::new();
        if message_roles {
            lines.push(finish_line(vec![
                Span::styled("● ", theme.fg(theme.accent)),
                Span::styled(
                    role.to_owned(),
                    theme.fg(theme.text).add_modifier(Modifier::BOLD),
                ),
            ]));
            if width < 16 {
                let rendered = crate::markdown::render(text, width.max(8), needle, theme);
                lines.extend(rendered.into_iter().map(|l| finish_line(l.spans)));
                return lines;
            }
            let body_width = width.saturating_sub(4).max(8);
            let rendered = crate::markdown::render(text, body_width, needle, theme);
            let rail = theme.fg(theme.accent);
            for line in rendered {
                let mut spans = vec![Span::styled("│ ", rail)];
                spans.extend(line.spans);
                lines.push(finish_line(spans));
            }
            return lines;
        }

        let body_width = width.saturating_sub(2).max(8);
        let rendered = crate::markdown::render(text, body_width, needle, theme);
        let prompt_style = theme.fg(theme.accent).add_modifier(Modifier::BOLD);
        for (idx, line) in rendered.into_iter().enumerate() {
            let mut spans = Vec::new();
            let lead = if idx == 0 {
                Span::styled("> ", prompt_style)
            } else {
                Span::styled("  ", pad_style)
            };
            spans.push(lead);
            let mut body_spans = line.spans.into_iter();
            if let Some(first) = body_spans.next()
                && first.content != "  "
            {
                spans.push(first);
            }
            spans.extend(body_spans);
            lines.push(finish_line(spans));
        }
        return lines;
    }

    let mut lines = Vec::new();
    if message_roles {
        lines.push(Line::from(vec![
            Span::styled("✦ ", theme.fg(accent).add_modifier(Modifier::BOLD)),
            Span::styled(
                role.to_owned(),
                theme.fg(theme.text).add_modifier(Modifier::BOLD),
            ),
        ]));
    }
    if width < 16 {
        let rendered = crate::markdown::render(text, width.max(8), needle, theme);
        lines.extend(rendered);
        return lines;
    }
    let body_width = width.saturating_sub(4).max(8);
    let rendered = crate::markdown::render(text, body_width, needle, theme);
    let rail = theme.fg(theme.hairline);
    for line in rendered {
        let mut spans = vec![Span::styled("│ ", rail)];
        spans.extend(line.spans);
        lines.push(Line::from(spans));
    }
    lines
}

/// Body column used by `role_block_lines` for an assistant block.
pub(crate) fn assistant_body_column(width: usize) -> usize {
    if width < 16 { 0 } else { 2 }
}

pub(crate) fn assistant_body_start_line(start_line: usize, message_roles: bool) -> usize {
    start_line + usize::from(message_roles)
}

pub(super) fn highlight_spans(
    text: &str,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let Some(needle) = needle.filter(|item| !item.is_empty()) else {
        return vec![Span::styled(text.to_owned(), theme.fg(theme.text))];
    };
    let lower = text.to_ascii_lowercase();
    let mut spans = Vec::new();
    let mut rest = text;
    let mut rest_lower = lower.as_str();
    while let Some(at) = rest_lower.find(needle) {
        if at > 0 {
            spans.push(Span::styled(rest[..at].to_owned(), theme.fg(theme.text)));
        }
        let end = at + needle.len();
        spans.push(Span::styled(
            rest[at..end].to_owned(),
            theme.fg(theme.amber).add_modifier(Modifier::BOLD),
        ));
        rest = &rest[end..];
        rest_lower = &rest_lower[end..];
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_owned(), theme.fg(theme.text)));
    }
    if spans.is_empty() {
        spans.push(Span::styled(text.to_owned(), theme.fg(theme.text)));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::{AssistantBlock, RevealState, conceal_line_consume, spinner, spinner_line};
    use crate::theme::Theme;

    fn spinner_line_text(tick: u64) -> String {
        let theme = Theme::dark();
        spinner_line(tick, &theme)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn spinner_line_shows_only_the_current_star() {
        for tick in [0_u64, 1, 19, 20, 38, 39] {
            let text = spinner_line_text(tick);
            let trimmed = text.trim();
            assert_eq!(trimmed, spinner(tick).to_string(), "tick {tick}: {text:?}");
            assert_eq!(trimmed.chars().count(), 1, "tick {tick}: {text:?}");
            assert!(!text.contains("正在处理"), "tick {tick}: {text:?}");
            assert!(!text.contains('●'), "tick {tick}: {text:?}");
            assert!(!text.contains('·'), "tick {tick}: {text:?}");
        }
        assert_eq!(spinner_line_text(0).trim(), "✦");
        assert_eq!(spinner_line_text(19).trim(), "✽");
        assert_eq!(spinner_line_text(20).trim(), "✼");
        assert_eq!(spinner_line_text(38).trim(), "✦");
    }

    #[test]
    fn conceal_consumes_exact_visible_grapheme_budget_across_short_lines() {
        let theme = Theme::dark();
        let mut lines = vec![
            ratatui::text::Line::from("│ abc"),
            ratatui::text::Line::from("│ de"),
        ];
        let first = conceal_line_consume(&mut lines[0], 2, 1);
        assert_eq!(first, 1);
        assert_eq!(lines[0].to_string(), "│ a  ");
        let second = conceal_line_consume(&mut lines[1], 2, 0);
        assert_eq!(second, 0);
        assert_eq!(lines[1].to_string(), "│   ");
        let _ = theme;
    }

    #[test]
    fn body_column_preserves_rail_and_counts_spaces() {
        let mut line = ratatui::text::Line::from("│ a b");
        let consumed = conceal_line_consume(&mut line, 2, 2);
        assert_eq!(consumed, 2);
        assert_eq!(line.to_string(), "│ a  ");
    }

    #[test]
    fn reveal_counts_advance_with_elapsed_time_and_clamp() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.begin_at("ses", start);
        let block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), start, false),
            vec![Some(0)]
        );
        let later = start + std::time::Duration::from_millis(48);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), later, false),
            vec![Some(2)]
        );
        let done = start + std::time::Duration::from_millis(24 * 10);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), done, false),
            vec![None]
        );
    }

    #[test]
    fn reduce_motion_clears_reveal_progress() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        let block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        state.advance("ses", std::slice::from_ref(&block), start, true);
        assert!(state.entries.is_empty());
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), start, true),
            vec![None]
        );
    }

    #[test]
    fn reduce_motion_rebase_suppresses_live_reveal_until_motion_returns() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.rebase_at("ses", std::slice::from_ref(&block), Some(start), true);
        assert!(!state.reveal_active(start));
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), start, true),
            vec![None]
        );

        let next = start + std::time::Duration::from_millis(24);
        block.text.push_str("e");
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![None]
        );
    }

    #[test]
    fn live_reveal_keeps_progress_after_full_display_and_continues_with_delta() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        let done = start + std::time::Duration::from_millis(24 * 10);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), done, false),
            vec![None]
        );
        assert!(state.entries.contains_key(&block.key));

        block.text.push_str("ef");
        let next = done + std::time::Duration::from_millis(1);
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![Some(4)]
        );
        let later = next + std::time::Duration::from_millis(48);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), later, false),
            vec![None]
        );
    }

    #[test]
    fn live_to_completed_preserves_reveal_progress() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let live = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "hello".to_owned(),
            key: "live:daemon:1".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&live), start, false);
        let completed = AssistantBlock {
            key: "assistant:1".to_owned(),
            live: false,
            ..live.clone()
        };
        let later = start + std::time::Duration::from_millis(48);
        state.advance("ses", std::slice::from_ref(&completed), later, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&completed), later, false),
            vec![Some(2)]
        );
    }

    #[test]
    fn live_reveal_resumes_from_visible_prefix_when_seen_key_lost_entry() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        state.entries.clear();
        block.text.push_str("e");
        let next = start + std::time::Duration::from_millis(48);
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![Some(4)]
        );
        let later = next + std::time::Duration::from_millis(24);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), later, false),
            vec![None]
        );
    }

    #[test]
    fn reduce_motion_toggle_back_does_not_hide_running_live_text() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, true);
        let next = start + std::time::Duration::from_millis(24);
        block.text.push_str("e");
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![None]
        );
    }

    #[test]
    fn historical_blocks_are_baseline_and_new_completed_blocks_reveal_from_start() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let historical = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "history".to_owned(),
            key: "assistant:history".to_owned(),
            live: false,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&historical), start, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&historical), start, false),
            vec![None]
        );
        let fresh = AssistantBlock {
            key: "assistant:fresh".to_owned(),
            text: "fresh reply".to_owned(),
            ..historical.clone()
        };
        let next = start + std::time::Duration::from_millis(1);
        state.advance("ses", &[historical.clone(), fresh.clone()], next, false);
        assert_eq!(
            state.counts("ses", &[historical, fresh], next, false),
            vec![None, Some(0)]
        );
    }
}
