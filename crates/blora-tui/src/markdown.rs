// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Lightweight Markdown → ratatui lines for the transcript.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::Theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockKind {
    Paragraph,
    Heading,
    List,
    Code,
    Table,
    Quote,
    Hr,
}

/// Render Markdown into wrapped transcript body lines (already indented).
#[must_use]
pub fn render(text: &str, width: usize, needle: Option<&str>, theme: &Theme) -> Vec<Line<'static>> {
    render_with_state(text, width, needle, theme, None)
}

/// Render Markdown while reusing completed blocks from a cached prefix.
///
/// The streaming fast path keeps everything before the last paragraph or
/// fenced-code region in `prefix` and only re-parses the tail. The caller owns
/// the state so completed blocks are not copied on every streaming frame.
pub(crate) fn render_incremental(
    text: &str,
    width: usize,
    needle: Option<&str>,
    theme: &Theme,
    state: &mut RenderState,
) -> Vec<Line<'static>> {
    if !state.matches(text, width, needle, theme) {
        state.reset(width, needle, theme);
    }
    render_with_state(text, width, needle, theme, Some(state))
}

#[derive(Clone, Debug)]
pub(crate) struct RenderState {
    prefix: Vec<Line<'static>>,
    source_prefix: String,
    tail_start: usize,
    last_block: Option<BlockKind>,
    width: usize,
    needle: String,
    theme: Theme,
    markdown_block_spacing: bool,
}

impl Default for RenderState {
    fn default() -> Self {
        Self {
            prefix: Vec::new(),
            source_prefix: String::new(),
            tail_start: 0,
            last_block: None,
            width: 0,
            needle: String::new(),
            theme: Theme::current(),
            markdown_block_spacing: false,
        }
    }
}

impl RenderState {
    fn matches(&self, text: &str, width: usize, needle: Option<&str>, theme: &Theme) -> bool {
        self.width == width.max(8)
            && self.needle == needle.unwrap_or("")
            && self.theme == *theme
            && self.markdown_block_spacing == crate::settings::markdown_block_spacing()
            && self.tail_start <= text.len()
            && text.is_char_boundary(self.tail_start)
            && text[..self.tail_start] == self.source_prefix
    }

    fn reset(&mut self, width: usize, needle: Option<&str>, theme: &Theme) {
        self.prefix.clear();
        self.source_prefix.clear();
        self.tail_start = 0;
        self.last_block = None;
        self.width = width.max(8);
        self.needle.clear();
        self.needle.push_str(needle.unwrap_or(""));
        self.theme = *theme;
        self.markdown_block_spacing = crate::settings::markdown_block_spacing();
    }

    fn commit_checkpoint(
        &mut self,
        text: &str,
        out: &[Line<'static>],
        tail_start: usize,
        prefix_end: usize,
        last_block: Option<BlockKind>,
    ) {
        let tail_start = tail_start.min(text.len());
        let prefix_end = prefix_end.min(out.len());
        if tail_start < self.tail_start || prefix_end < self.prefix.len() {
            return;
        }
        self.prefix
            .extend_from_slice(&out[self.prefix.len()..prefix_end]);
        self.tail_start = tail_start;
        self.last_block = last_block;
        self.source_prefix.clear();
        self.source_prefix.push_str(&text[..tail_start]);
    }
}

fn render_with_state(
    text: &str,
    width: usize,
    needle: Option<&str>,
    theme: &Theme,
    mut state: Option<&mut RenderState>,
) -> Vec<Line<'static>> {
    let width = width.max(8);
    let mut out = Vec::new();
    let mut scan_start = 0usize;
    let mut last_block: Option<BlockKind> = None;
    let mut checkpoint_start = None;
    let mut checkpoint_end = None;
    let mut checkpoint_block = None;
    if let Some(state) = state.as_deref()
        && state.matches(text, width, needle, theme)
    {
        out.extend(state.prefix.iter().cloned());
        scan_start = state.tail_start;
        last_block = state.last_block;
        checkpoint_start = Some(state.tail_start);
        checkpoint_end = Some(state.prefix.len());
        checkpoint_block = state.last_block;
    }
    let mut in_fence = false;
    let mut fence_lang = String::new();
    let mut fence_buf: Vec<String> = Vec::new();
    let mut table_buf: Vec<String> = Vec::new();
    let mut paragraph: Vec<String> = Vec::new();

    let push_block = |out: &mut Vec<Line<'static>>,
                      last_block: &mut Option<BlockKind>,
                      kind: BlockKind,
                      lines: Vec<Line<'static>>| {
        if lines.is_empty() {
            return;
        }
        let compact_same = matches!(
            (*last_block, kind),
            (Some(BlockKind::List), BlockKind::List) | (Some(BlockKind::Quote), BlockKind::Quote)
        );
        if crate::settings::markdown_block_spacing() && !out.is_empty() && !compact_same {
            out.push(indent_line(Vec::new(), theme));
        }
        out.extend(lines);
        *last_block = Some(kind);
    };

    let flush_para = |out: &mut Vec<Line<'static>>,
                      last_block: &mut Option<BlockKind>,
                      paragraph: &mut Vec<String>| {
        if paragraph.is_empty() {
            return;
        }
        let joined = paragraph.join("\n");
        paragraph.clear();
        push_block(
            out,
            last_block,
            BlockKind::Paragraph,
            render_block(&joined, width, needle, theme),
        );
    };

    let tail_text = &text[scan_start..];
    let mut consumed = scan_start;
    for raw in tail_text.split('\n') {
        let raw_start = consumed;
        consumed = consumed.saturating_add(raw.len()).saturating_add(1);
        // `split('\n')` yields one synthetic empty item after a trailing
        // newline. Treating it as a blank line would prematurely commit the
        // last paragraph/table as complete, so appending more text to that
        // same block would re-render differently from a full render.
        if raw.is_empty() && raw_start == text.len() {
            continue;
        }
        let trimmed = raw.trim_end();
        if let Some(rest) = fence_marker(trimmed) {
            if in_fence {
                push_block(
                    &mut out,
                    &mut last_block,
                    BlockKind::Code,
                    render_fence(&fence_lang, &fence_buf, width, needle, theme),
                );
                fence_buf.clear();
                fence_lang.clear();
                in_fence = false;
            } else {
                flush_para(&mut out, &mut last_block, &mut paragraph);
                fence_lang.clear();
                fence_lang.push_str(rest.trim());
                checkpoint_start = Some(raw_start);
                checkpoint_end = Some(out.len());
                checkpoint_block = last_block;
                in_fence = true;
            }
            continue;
        }
        if in_fence {
            fence_buf.push(raw.to_owned());
            continue;
        }
        if is_table_line(trimmed) {
            flush_para(&mut out, &mut last_block, &mut paragraph);
            table_buf.push(trimmed.to_owned());
            continue;
        }
        if !table_buf.is_empty() {
            push_block(
                &mut out,
                &mut last_block,
                BlockKind::Table,
                flush_table(&mut table_buf, width, needle, theme),
            );
        }
        if trimmed.trim().is_empty() {
            flush_para(&mut out, &mut last_block, &mut paragraph);
            if paragraph.is_empty() && table_buf.is_empty() {
                checkpoint_start = Some(consumed.min(text.len()));
                checkpoint_end = Some(out.len());
                checkpoint_block = last_block;
            }
            continue;
        }
        if heading_level(trimmed).is_some()
            || is_hr(trimmed)
            || list_prefix(trimmed).is_some()
            || trimmed.starts_with('>')
        {
            flush_para(&mut out, &mut last_block, &mut paragraph);
            let kind = if heading_level(trimmed).is_some() {
                BlockKind::Heading
            } else if is_hr(trimmed) {
                BlockKind::Hr
            } else if list_prefix(trimmed).is_some() {
                BlockKind::List
            } else {
                BlockKind::Quote
            };
            push_block(
                &mut out,
                &mut last_block,
                kind,
                render_block(trimmed, width, needle, theme),
            );
            continue;
        }
        paragraph.push(trimmed.to_owned());
    }
    if in_fence {
        push_block(
            &mut out,
            &mut last_block,
            BlockKind::Code,
            render_fence(&fence_lang, &fence_buf, width, needle, theme),
        );
    }
    if !table_buf.is_empty() {
        push_block(
            &mut out,
            &mut last_block,
            BlockKind::Table,
            flush_table(&mut table_buf, width, needle, theme),
        );
    }
    flush_para(&mut out, &mut last_block, &mut paragraph);
    if out.is_empty() {
        out.push(indent_line(Vec::new(), theme));
    }
    if let (Some(state), Some(tail_start), Some(prefix_end)) =
        (state.as_deref_mut(), checkpoint_start, checkpoint_end)
    {
        state.commit_checkpoint(text, &out, tail_start, prefix_end, checkpoint_block);
    }
    out
}

/// Render a fenced block: an interface fence that parses and validates is
/// shown as its plain-text fallback; anything else stays a code block so the
/// raw source (including user examples) is never lost.
fn render_fence(
    lang: &str,
    lines: &[String],
    width: usize,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if lang.trim() == blora_ui_lang::FENCE_LANG {
        let source = lines.join("\n");
        if let Ok(parsed) = blora_ui_lang::parse(&source)
            && blora_ui_lang::validate(&source, &parsed).is_ok()
            && let Ok(fallback) = blora_ui_lang::fallback_text(&parsed)
            && !fallback.trim().is_empty()
        {
            return render_block(&fallback, width, needle, theme);
        }
    }
    render_code_block(lines, width, needle, theme)
}

fn fence_marker(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with("```") {
        Some(&t[3..])
    } else if t.starts_with("~~~") {
        Some(&t[3..])
    } else {
        None
    }
}

fn heading_level(line: &str) -> Option<(u8, &str)> {
    let t = line.trim_start();
    let hashes = t.chars().take_while(|ch| *ch == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    t.get(hashes..)
        .and_then(|rest| rest.strip_prefix(' '))
        .map(|rest| (hashes as u8, rest.trim()))
}

fn is_table_line(line: &str) -> bool {
    let t = line.trim();
    t.contains('|') && !t.starts_with("```")
}

fn is_table_sep_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let t = cell.trim();
            let inner = t.trim_matches(':').trim();
            !inner.is_empty() && inner.chars().all(|ch| ch == '-')
        })
}

fn split_table_row(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    t.split('|').map(|cell| cell.trim().to_owned()).collect()
}

fn flush_table(
    rows: &mut Vec<String>,
    width: usize,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let raw = std::mem::take(rows);
    if raw.len() < 2
        || !raw
            .iter()
            .any(|line| is_table_sep_row(&split_table_row(line)))
    {
        return raw
            .into_iter()
            .flat_map(|line| render_block(&line, width, needle, theme))
            .collect();
    }
    render_table(&raw, width, needle, theme)
}

#[derive(Clone, Copy)]
enum Align {
    Left,
    Center,
    Right,
}

fn parse_align(cell: &str) -> Align {
    let t = cell.trim();
    match (t.starts_with(':'), t.ends_with(':')) {
        (true, true) => Align::Center,
        (false, true) => Align::Right,
        _ => Align::Left,
    }
}

fn visible_cell_width(text: &str) -> usize {
    let mut width = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => {}
            '`' => {}
            '_' if chars.peek() == Some(&'_') => {
                chars.next();
            }
            '~' if chars.peek() == Some(&'~') => {
                chars.next();
            }
            _ => width += ch.width().unwrap_or(0),
        }
    }
    width.max(1)
}

fn fit_columns(natural: &[usize], usable: usize) -> Vec<usize> {
    let cols = natural.len();
    if cols == 0 {
        return Vec::new();
    }
    let sep = 3 * cols.saturating_sub(1);
    let budget = usable.saturating_sub(sep).max(cols);
    let sum: usize = natural.iter().sum();
    if sum <= budget {
        return natural.to_vec();
    }
    let min_w = (budget / cols).clamp(1, 8).min(4).max(1);
    if min_w.saturating_mul(cols) > budget {
        return vec![(budget / cols).max(1); cols];
    }
    let extra = budget - min_w * cols;
    let weights: Vec<usize> = natural
        .iter()
        .map(|width| width.saturating_sub(min_w).max(1))
        .collect();
    let weight_sum: usize = weights.iter().sum::<usize>().max(1);
    let mut out = vec![min_w; cols];
    let mut used = 0usize;
    for index in 0..cols {
        let add = extra * weights[index] / weight_sum;
        out[index] += add;
        used += add;
    }
    let mut rem = extra.saturating_sub(used);
    let mut order: Vec<usize> = (0..cols).collect();
    order.sort_by_key(|&index| std::cmp::Reverse(natural[index]));
    for index in order {
        if rem == 0 {
            break;
        }
        out[index] += 1;
        rem -= 1;
    }
    out
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| span.content.width()).sum()
}

fn pad_spans(
    mut spans: Vec<Span<'static>>,
    width: usize,
    align: Align,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let used = spans_width(&spans);
    if used >= width {
        return spans;
    }
    let pad = Span::styled(" ".repeat(width - used), theme.fg(theme.text));
    match align {
        Align::Left => {
            spans.push(pad);
            spans
        }
        Align::Right => {
            let mut out = vec![pad];
            out.append(&mut spans);
            out
        }
        Align::Center => {
            let total = width - used;
            let left = total / 2;
            let mut out = Vec::new();
            if left > 0 {
                out.push(Span::styled(" ".repeat(left), theme.fg(theme.text)));
            }
            out.append(&mut spans);
            if total - left > 0 {
                out.push(Span::styled(" ".repeat(total - left), theme.fg(theme.text)));
            }
            out
        }
    }
}

fn render_table(
    lines: &[String],
    width: usize,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let parsed: Vec<Vec<String>> = lines.iter().map(|line| split_table_row(line)).collect();
    let sep_at = parsed.iter().position(|row| is_table_sep_row(row));
    let aligns = sep_at
        .map(|index| {
            parsed[index]
                .iter()
                .map(|cell| parse_align(cell))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut body: Vec<(bool, Vec<String>)> = Vec::new();
    for (index, row) in parsed.into_iter().enumerate() {
        if sep_at == Some(index) {
            continue;
        }
        body.push((sep_at.is_some_and(|sep| index < sep), row));
    }
    if body.is_empty() {
        return Vec::new();
    }
    let cols = body.iter().map(|(_, row)| row.len()).max().unwrap_or(0);
    if cols == 0 {
        return Vec::new();
    }
    let mut natural = vec![1usize; cols];
    for (_, row) in &body {
        for (index, cell) in row.iter().enumerate() {
            natural[index] = natural[index].max(visible_cell_width(cell));
        }
    }
    let usable = width.max(cols);
    let col_w = fit_columns(&natural, usable);
    let base = theme.fg(theme.text);
    let mut out = Vec::new();
    for (is_header, row) in body {
        let mut wrapped: Vec<Vec<Vec<Span<'static>>>> = Vec::with_capacity(cols);
        let mut height = 1usize;
        for index in 0..cols {
            let cell = row.get(index).map(String::as_str).unwrap_or("");
            let mut spans = render_inlines(cell, base, needle, theme);
            if is_header {
                spans = spans
                    .into_iter()
                    .map(|span| Span::styled(span.content, span.style.add_modifier(Modifier::BOLD)))
                    .collect();
            }
            let lines = wrap_spans(spans, col_w[index].max(1), theme);
            height = height.max(lines.len().max(1));
            wrapped.push(lines);
        }
        for line_idx in 0..height {
            let mut spans = Vec::new();
            for index in 0..cols {
                if index > 0 {
                    spans.push(Span::styled(" │ ".to_owned(), theme.mute()));
                }
                let piece = wrapped[index].get(line_idx).cloned().unwrap_or_default();
                let align = aligns.get(index).copied().unwrap_or(Align::Left);
                spans.extend(pad_spans(piece, col_w[index].max(1), align, theme));
            }
            out.push(indent_line(spans, theme));
        }
        if is_header {
            let mut rule = String::new();
            for index in 0..cols {
                if index > 0 {
                    rule.push_str("─┼─");
                }
                rule.push_str(&"─".repeat(col_w[index].max(1)));
            }
            out.push(indent_line(vec![Span::styled(rule, theme.mute())], theme));
        }
    }
    out
}

fn is_hr(line: &str) -> bool {
    let t: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
    t.len() >= 3 && t.chars().all(|ch| ch == '-' || ch == '*' || ch == '_')
}

fn list_prefix(line: &str) -> Option<(&str, &str)> {
    let t = line.trim_start();
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(marker) {
            return Some(("• ", rest));
        }
    }
    let digits = t.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &t[digits..];
        if let Some(body) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            let n = &t[..digits];
            return Some((n, body));
        }
    }
    None
}

fn render_block(
    text: &str,
    width: usize,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if let Some((level, title)) = heading_level(text) {
        let style = match level {
            1 => theme.fg(theme.rose).add_modifier(Modifier::BOLD),
            2 => theme.fg(theme.sage).add_modifier(Modifier::BOLD),
            _ => theme.fg(theme.text).add_modifier(Modifier::BOLD),
        };
        return wrap_spans(render_inlines(title, style, needle, theme), width, theme)
            .into_iter()
            .map(|spans| indent_line(spans, theme))
            .collect();
    }
    if is_hr(text) {
        let rule = "─".repeat(width.saturating_sub(2).max(3));
        return vec![indent_line(vec![Span::styled(rule, theme.mute())], theme)];
    }
    if let Some(rest) = text.trim_start().strip_prefix('>') {
        let body = rest.strip_prefix(' ').unwrap_or(rest);
        return wrap_spans(
            render_inlines(
                body,
                theme.fg(theme.text_dim).add_modifier(Modifier::ITALIC),
                needle,
                theme,
            ),
            width.saturating_sub(2),
            theme,
        )
        .into_iter()
        .map(|row| {
            let mut spans = vec![Span::styled("│ ".to_owned(), theme.mute())];
            spans.extend(row);
            indent_line(spans, theme)
        })
        .collect();
    }
    if let Some((marker, body)) = list_prefix(text) {
        let marker = if marker == "• " {
            "• ".to_owned()
        } else {
            format!("{marker}. ")
        };
        let marker_w = marker.width();
        let inner_w = width.saturating_sub(marker_w).max(8);
        let rows = wrap_spans(
            render_inlines(body, theme.fg(theme.text), needle, theme),
            inner_w,
            theme,
        );
        return rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                let lead = if index == 0 {
                    marker.clone()
                } else {
                    " ".repeat(marker_w)
                };
                let mut spans = vec![Span::styled(lead, theme.fg(theme.text_dim))];
                spans.extend(row);
                indent_line(spans, theme)
            })
            .collect();
    }
    wrap_spans(
        render_inlines(text, theme.fg(theme.text), needle, theme),
        width,
        theme,
    )
    .into_iter()
    .map(|spans| indent_line(spans, theme))
    .collect()
}

fn render_code_block(
    lines: &[String],
    width: usize,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let inner = width.saturating_sub(2).max(4);
    let style = theme.fg(theme.sage);
    let mut out = Vec::new();
    if lines.is_empty() {
        out.push(indent_line(
            vec![Span::styled("│ ".to_owned(), theme.mute())],
            theme,
        ));
        return out;
    }
    for line in lines {
        let shown = if line.width() > inner {
            crate::view::wrap_text(line, inner)
        } else {
            vec![line.clone()]
        };
        for piece in shown {
            let mut spans = vec![Span::styled("│ ".to_owned(), theme.mute())];
            spans.extend(highlight(piece, style, needle, theme));
            out.push(indent_line(spans, theme));
        }
    }
    out
}

fn render_inlines(
    text: &str,
    base: Style,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut rest = text;
    let mut prev = None;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = find_ascii(after, '`') {
                let (inner, next) = after.split_at(end);
                out.extend(highlight(
                    inner.to_owned(),
                    theme.fg(theme.amber),
                    needle,
                    theme,
                ));
                rest = &next[1..];
                prev = Some('`');
                continue;
            }
        }
        let bold_delim = if rest.starts_with("**") {
            Some("**")
        } else if rest.starts_with("__") {
            Some("__")
        } else {
            None
        };
        if let Some(delim) = bold_delim {
            let after = &rest[2..];
            if let Some(end) = after.find(delim) {
                let (inner, next) = after.split_at(end);
                out.extend(highlight(
                    inner.to_owned(),
                    base.add_modifier(Modifier::BOLD),
                    needle,
                    theme,
                ));
                rest = &next[2..];
                prev = delim.chars().last();
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("~~") {
            if let Some(end) = after.find("~~") {
                let (inner, next) = after.split_at(end);
                out.extend(highlight(
                    inner.to_owned(),
                    base.add_modifier(Modifier::CROSSED_OUT),
                    needle,
                    theme,
                ));
                rest = &next[2..];
                prev = Some('~');
                continue;
            }
        }
        if rest.starts_with('*') || (rest.starts_with('_') && italic_ok(prev)) {
            let mark = rest.as_bytes()[0] as char;
            let after = &rest[1..];
            if let Some(end) = find_ascii_nonempty(after, mark) {
                let (inner, next) = after.split_at(end);
                out.extend(highlight(
                    inner.to_owned(),
                    base.add_modifier(Modifier::ITALIC),
                    needle,
                    theme,
                ));
                rest = &next[1..];
                prev = Some(mark);
                continue;
            }
        }
        if rest.starts_with('[') {
            if let Some((label, href, next)) = parse_link(rest) {
                out.extend(highlight(
                    label,
                    theme.fg(theme.sage).add_modifier(Modifier::UNDERLINED),
                    needle,
                    theme,
                ));
                if !href.is_empty() {
                    out.push(Span::styled(format!(" ({href})"), theme.mute()));
                }
                rest = next;
                prev = Some(')');
                continue;
            }
        }
        let first_end = rest.chars().next().map_or(0, char::len_utf8);
        let tail = rest[first_end..].as_bytes();
        let next_marker = [
            memchr::memchr(b'`', tail),
            memchr::memchr(b'*', tail),
            memchr::memchr(b'_', tail),
            memchr::memchr(b'~', tail),
            memchr::memchr(b'[', tail),
        ]
        .into_iter()
        .flatten()
        .min();
        let end = next_marker.map_or(rest.len(), |index| first_end + index);
        let chunk = &rest[..end];
        out.extend(highlight(chunk.to_owned(), base, needle, theme));
        prev = chunk.chars().last().or(prev);
        rest = &rest[end..];
    }
    out
}

fn italic_ok(prev: Option<char>) -> bool {
    !prev.is_some_and(|ch| ch.is_ascii_alphanumeric())
}

fn find_ascii(text: &str, mark: char) -> Option<usize> {
    text.find(mark)
}

fn find_ascii_nonempty(text: &str, mark: char) -> Option<usize> {
    find_ascii(text, mark).filter(|end| *end > 0)
}

fn parse_link(text: &str) -> Option<(String, String, &str)> {
    let after_bracket = text.strip_prefix('[')?;
    let close = find_ascii_nonempty(after_bracket, ']')?;
    let (label, rest) = after_bracket.split_at(close);
    let after_open = rest.strip_prefix("](")?;
    let end = find_ascii_nonempty(after_open, ')')?;
    let (href, next) = after_open.split_at(end);
    if label.is_empty() || href.is_empty() {
        return None;
    }
    Some((label.to_owned(), href.to_owned(), &next[1..]))
}

fn highlight(
    text: String,
    style: Style,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let Some(needle) = needle.filter(|item| !item.is_empty()) else {
        return vec![Span::styled(text, style)];
    };
    if find_ascii_lowercase(&text, needle).is_none() {
        return vec![Span::styled(text, style)];
    }
    let lower = text.to_ascii_lowercase();
    let mut spans = Vec::new();
    let mut rest = text.as_str();
    let mut rest_lower = lower.as_str();
    let hit = theme.fg(theme.amber).add_modifier(Modifier::BOLD);
    while let Some(at) = rest_lower.find(needle) {
        if at > 0 {
            spans.push(Span::styled(rest[..at].to_owned(), style));
        }
        let end = at + needle.len();
        spans.push(Span::styled(rest[at..end].to_owned(), hit));
        rest = &rest[end..];
        rest_lower = &rest_lower[end..];
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_owned(), style));
    }
    if spans.is_empty() {
        spans.push(Span::styled(text, style));
    }
    spans
}

fn find_ascii_lowercase(haystack: &str, needle: &str) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return Some(0);
    }
    let end = haystack.len().checked_sub(needle.len())?;
    let first = needle[0].to_ascii_lowercase();
    let mut start = 0;
    while start <= end {
        if haystack[start].to_ascii_lowercase() == first
            && haystack[start..start + needle.len()]
                .iter()
                .zip(needle)
                .all(|(&left, &right)| left.to_ascii_lowercase() == right)
        {
            return Some(start);
        }
        start += 1;
    }
    None
}

fn wrap_spans(spans: Vec<Span<'static>>, width: usize, _theme: &Theme) -> Vec<Vec<Span<'static>>> {
    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut w = 0usize;
    for span in spans {
        let style = span.style;
        let content: &str = &span.content;
        let mut start = 0usize;
        for (index, ch) in content.char_indices() {
            let cw = if ch.is_ascii() {
                1
            } else {
                ch.width().unwrap_or(0)
            };
            if w + cw > width && w > 0 {
                if index > start {
                    lines
                        .last_mut()
                        .expect("line")
                        .push(Span::styled(content[start..index].to_owned(), style));
                }
                lines.push(Vec::new());
                w = 0;
                start = index;
            }
            w += cw;
        }
        if start < content.len() {
            lines
                .last_mut()
                .expect("line")
                .push(Span::styled(content[start..].to_owned(), style));
        }
    }
    lines
}

fn indent_line(spans: Vec<Span<'static>>, theme: &Theme) -> Line<'static> {
    let mut all = vec![Span::styled("  ", theme.fg(theme.text))];
    all.extend(spans);
    Line::from(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn theme() -> Theme {
        Theme::current()
    }

    fn flat(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_heading_bold_code_and_list() {
        let md = "# Hello\n\nThis is **bold** and `code`.\n\n- one\n- two\n";
        let lines = render(md, 40, None, &theme());
        let text = flat(&lines);
        assert!(text.contains("Hello"), "{text}");
        assert!(text.contains("bold"), "{text}");
        assert!(text.contains("code"), "{text}");
        assert!(text.contains("• "), "{text}");
        let hello = lines
            .iter()
            .find(|line| line.spans.iter().any(|span| span.content.contains("Hello")))
            .expect("heading line");
        assert!(
            hello
                .spans
                .iter()
                .any(|span| span.style.add_modifier.contains(Modifier::BOLD))
        );
    }

    #[test]
    fn renders_valid_blora_ui_fence_as_fallback_text() {
        let md = "结论如下。\n\n```blora-ui\n$n = 3\nroot = Col([Title(\"数量\"), Slider($n, 0, 10, 1, \"个数\")], 2)\n```\n\n后记";
        let lines = render(md, 40, None, &theme());
        let text = flat(&lines);
        assert!(text.contains("数量"), "{text}");
        assert!(text.contains("个数: 3"), "{text}");
        assert!(
            !text.contains("root = Col"),
            "the fence source is replaced: {text}"
        );
        assert!(text.contains("结论如下"), "{text}");
        assert!(text.contains("后记"), "{text}");
    }

    #[test]
    fn keeps_invalid_blora_ui_fence_as_code_block() {
        let md = "```blora-ui\nroot = Missing(\"x\")\n```";
        let lines = render(md, 40, None, &theme());
        let text = flat(&lines);
        assert!(text.contains("root = Missing"), "{text}");
    }

    #[test]
    fn renders_fenced_code() {
        let md = "```rs\nfn main() {}\n```";
        let lines = render(md, 40, None, &theme());
        let text = flat(&lines);
        assert!(text.contains("fn main()"), "{text}");
        assert!(text.contains("│ "), "{text}");
    }

    #[test]
    fn renders_pipe_table_with_aligned_columns() {
        let md = "| Name | Qty |\n| --- | ---: |\n| apples | 12 |\n| tea | 3 |\n";
        let lines = render(md, 40, None, &theme());
        let text = flat(&lines);
        assert!(text.contains("Name"), "{text}");
        assert!(text.contains("apples"), "{text}");
        assert!(text.contains("│"), "{text}");
        assert!(text.contains("┼"), "{text}");
        assert!(
            !text.contains("| ---"),
            "separator row should not be shown raw: {text}"
        );
    }

    #[test]
    fn table_cells_wrap_instead_of_dropping_text() {
        let md = "| Col |\n| --- |\n| this-is-a-very-long-cell-value |\n";
        let lines = render(md, 16, None, &theme());
        let text = flat(&lines);
        assert!(text.contains("this-is-a"), "{text}");
        assert!(
            text.contains("cell-value") || text.contains("value"),
            "{text}"
        );
        assert!(!text.contains('…'), "must wrap, not truncate: {text}");
    }

    #[test]
    fn table_cells_render_inline_bold() {
        let md = "| Name |\n| --- |\n| **bold** |\n";
        let lines = render(md, 24, None, &theme());
        let has_bold = lines.iter().any(|line| {
            line.spans.iter().any(|span| {
                span.content.contains("bold") && span.style.add_modifier.contains(Modifier::BOLD)
            })
        });
        assert!(has_bold, "cell markdown bold should apply");
        let text = flat(&lines);
        assert!(!text.contains("**"), "markers should be consumed: {text}");
    }

    #[test]
    fn inserts_blank_lines_between_blocks_while_keeping_lists_compact() {
        let md = "Intro paragraph.\n\n- first item\n- second item\n\nClosing paragraph.";
        let lines = render(md, 40, None, &theme());
        let rendered: Vec<String> = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        assert_eq!(rendered.len(), 6, "{rendered:?}");
        assert!(rendered[0].contains("Intro paragraph."));
        assert_eq!(rendered[1].trim(), "");
        assert!(rendered[2].contains("• first item"));
        assert!(rendered[3].contains("• second item"));
        assert_eq!(rendered[4].trim(), "");
        assert!(rendered[5].contains("Closing paragraph."));
    }

    #[test]
    fn incremental_render_matches_full_render_across_streaming_chunks() {
        let md = "# 标题\n\n第一段 **粗体** 与 `code`。\n\n- 条目一\n- 条目二\n\n| 名称 | 数值 |\n| --- | ---: |\n| 测试 | 42 |\n\n```rust\nfn main() { println!(\"你好\"); }\n```\n\n结尾 **高亮 needle**";
        let width = 32;
        let needle = Some("needle");
        let theme = theme();
        let mut state = RenderState::default();
        let mut end = 0usize;
        for ch in md.chars() {
            end += ch.len_utf8();
            if !md.is_char_boundary(end) {
                continue;
            }
            let prefix = &md[..end];
            let expected = render(prefix, width, needle, &theme);
            let actual = render_incremental(prefix, width, needle, &theme, &mut state);
            assert_eq!(flat(&actual), flat(&expected), "prefix={prefix:?}");
            assert_eq!(actual, expected, "prefix={prefix:?}");
        }
    }

    #[test]
    fn incremental_state_resets_when_width_or_needle_changes() {
        let theme = theme();
        let mut state = RenderState::default();
        let text = "alpha **beta**\n\ngamma";
        let first = render_incremental(text, 24, None, &theme, &mut state);
        assert_eq!(first, render(text, 24, None, &theme));
        let second = render_incremental(text, 12, Some("beta"), &theme, &mut state);
        assert_eq!(second, render(text, 12, Some("beta"), &theme));
        let third = render_incremental(
            "alpha **beta**\n\ngamma delta",
            12,
            Some("beta"),
            &theme,
            &mut state,
        );
        assert_eq!(
            third,
            render("alpha **beta**\n\ngamma delta", 12, Some("beta"), &theme)
        );
    }
}
