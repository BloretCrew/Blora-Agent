// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;

pub(super) fn feedback_lines(feedback: Option<&str>, width: usize) -> Vec<String> {
    wrap_text(feedback.unwrap_or("暂无操作输出"), width)
}

pub(super) fn diff_style(line: &str, theme: &Theme) -> Style {
    let accent = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ")
    {
        return theme.fg(theme.text_dim);
    } else if line.starts_with('+') {
        theme.sage
    } else if line.starts_with('-') {
        theme.rust
    } else if line.starts_with("@@") {
        theme.rose
    } else {
        return theme.base();
    };
    let background = match (theme.bg, accent) {
        (Color::Rgb(r, g, b), Color::Rgb(ar, ag, ab)) => {
            let blend = |base: u8, tint: u8| ((u16::from(base) * 3 + u16::from(tint)) / 4) as u8;
            Color::Rgb(blend(r, ar), blend(g, ag), blend(b, ab))
        }
        _ => theme.bg_select,
    };
    theme.fg(accent).bg(background)
}

pub(super) fn graph_lines(log: &str, theme: &Theme) -> Vec<Line<'static>> {
    log.lines()
        .map(|line| {
            let prefix_end = line
                .char_indices()
                .find(|(_, ch)| !matches!(ch, ' ' | '*' | '|' | '/' | '\\' | '_' | '-' | '.'))
                .map_or(line.len(), |(offset, _)| offset);
            let (graph, text) = line.split_at(prefix_end);
            let colors = [theme.rose, theme.sage, theme.amber, theme.text_dim];
            let mut spans: Vec<Span<'static>> = graph
                .chars()
                .enumerate()
                .map(|(column, ch)| {
                    let glyph = match ch {
                        '*' => '●',
                        '|' => '│',
                        '_' | '-' => '─',
                        '/' => '╱',
                        '\\' => '╲',
                        ch => ch,
                    };
                    Span::styled(
                        glyph.to_string(),
                        theme.fg(colors[(column / 2) % colors.len()]),
                    )
                })
                .collect();
            if let Some((hash, subject)) = text.split_once(' ') {
                spans.push(Span::styled(hash.to_owned(), theme.mute()));
                spans.push(Span::raw(" "));
                if subject.starts_with('(')
                    && let Some(end) = subject.find(") ")
                {
                    spans.push(Span::styled(
                        subject[..end + 1].to_owned(),
                        theme.fg(theme.sage),
                    ));
                    spans.push(Span::styled(
                        subject[end + 1..].to_owned(),
                        theme.fg(theme.text),
                    ));
                } else {
                    spans.push(Span::styled(subject.to_owned(), theme.fg(theme.text)));
                }
            } else {
                spans.push(Span::styled(text.to_owned(), theme.fg(theme.text)));
            }
            Line::from(spans)
        })
        .collect()
}
