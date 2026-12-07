// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Canvas overlays for approvals, command suggestions, and notices.

use super::*;

pub(super) fn render_rule(frame: &mut Frame<'_>, area: Rect, theme: &Theme) {
    // Liquid has no outlines: a faint hairline only where the compact layout
    // needs to separate the header from the conversation.
    let inner = inset(area);
    let line = "─".repeat(inner.width as usize);
    frame.render_widget(
        Paragraph::new(line).style(theme.fg(liquid::mix(theme.hairline, theme.bg, 0.4))),
        inner,
    );
}

pub(super) fn render_approval(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let inner = inset(area);
    let Some(first) = model.pending.first() else {
        return;
    };
    let owner = model
        .right_panel
        .and_then(|panel| panel.chat.as_ref())
        .filter(|chat| chat.id == first.session_id)
        .map(|chat| chat.title());
    let summary_text = owner
        .map(|owner| format!("[{owner}] {}", first.summary))
        .unwrap_or_else(|| first.summary.clone());
    let summary = ellipsize(&summary_text, inner.width.saturating_sub(22) as usize);
    let allow_text = "y 允许";
    let deny_text = "n 拒绝";
    let mut x =
        inner.x + u16::try_from("!  ".width() + summary.width() + "   ".width()).unwrap_or(0);
    hits.allow = Some(Rect {
        x,
        y: inner.y,
        width: u16::try_from(allow_text.width()).unwrap_or(7),
        height: 1,
    });
    x = x.saturating_add(u16::try_from(allow_text.width() + "   ".width()).unwrap_or(10));
    hits.deny = Some(Rect {
        x,
        y: inner.y,
        width: u16::try_from(deny_text.width()).unwrap_or(6),
        height: 1,
    });
    let allow_hovered = hits.allow.is_some_and(|r| {
        model
            .pointer
            .is_some_and(|(col, row)| contains(r, col, row))
    });
    let deny_hovered = hits.deny.is_some_and(|r| {
        model
            .pointer
            .is_some_and(|(col, row)| contains(r, col, row))
    });
    let allow_style = if allow_hovered {
        theme.sage_bold().bg(theme.bg_select)
    } else {
        theme.sage_bold()
    };
    let deny_style = if deny_hovered {
        theme
            .fg(theme.rust)
            .add_modifier(Modifier::BOLD)
            .bg(theme.bg_select)
    } else {
        theme.fg(theme.rust).add_modifier(Modifier::BOLD)
    };
    let line = Line::from(vec![
        Span::styled("⚠  ", theme.fg(theme.amber).add_modifier(Modifier::BOLD)),
        Span::styled(summary, theme.fg(theme.amber)),
        Span::styled("   ", theme.mute()),
        Span::styled(allow_text, allow_style),
        Span::styled("   ", theme.mute()),
        Span::styled(deny_text, deny_style),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.bg_raised)),
        inner,
    );
}

pub(super) fn render_slash(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    let inner = inset(area);
    let capacity = usize::from(inner.height).min(slash::MAX_VISIBLE);
    if capacity == 0 {
        return;
    }
    let start = model.slash_selected.saturating_sub(capacity - 1);
    let end = model.slash_hits.len().min(start + capacity);
    let visible = if model.slash_hits.is_empty() {
        &[][..]
    } else {
        &model.slash_hits[start..end]
    };
    let label_w = visible
        .iter()
        .map(|cmd| slash_label(cmd).width())
        .max()
        .unwrap_or(8)
        .min((inner.width as usize).saturating_mul(3) / 5)
        .max(6);
    let hover_row = model.pointer.and_then(|(col, row)| {
        if contains(inner, col, row) {
            Some(usize::from(row.saturating_sub(inner.y)))
        } else {
            None
        }
    });
    let items: Vec<ListItem> = if visible.is_empty() {
        vec![ListItem::new(Span::styled(
            "  没有匹配的命令",
            theme.mute(),
        ))]
    } else {
        visible
            .iter()
            .enumerate()
            .map(|(idx, cmd)| {
                let abs = start + idx;
                let selected = abs == model.slash_selected;
                let hovered = hover_row == Some(idx);
                let prefix = "  ";
                let label = pad_right(&slash_label(cmd), label_w);
                hits.slash_rows.push((
                    Rect {
                        x: inner.x,
                        y: inner.y.saturating_add(u16::try_from(idx).unwrap_or(0)),
                        width: inner.width,
                        height: 1,
                    },
                    abs,
                ));
                // Liquid menu: glass rows, the selection filled with the accent.
                let (bg, fg) = if selected {
                    (theme.accent, theme.on_accent)
                } else if hovered {
                    (theme.glass_select, theme.text)
                } else {
                    (theme.glass, theme.text)
                };
                let prefix_style = Style::default().fg(fg).bg(bg);
                let about_style = if selected {
                    Style::default().fg(fg).bg(bg)
                } else {
                    theme.mute().bg(bg)
                };
                ListItem::new(Line::from(vec![
                    Span::styled(prefix, prefix_style),
                    Span::styled(
                        label,
                        Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  ", Style::default().bg(bg)),
                    Span::styled(cmd.about, about_style),
                ]))
            })
            .collect()
    };
    let mut state = ListState::default();
    if !visible.is_empty() {
        state.select(Some(model.slash_selected.saturating_sub(start)));
    }
    frame.render_stateful_widget(
        List::new(items)
            .style(Style::default().bg(theme.glass).fg(theme.text))
            .highlight_style(
                Style::default()
                    .bg(theme.accent)
                    .fg(theme.on_accent)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol(""),
        inner,
        &mut state,
    );
}

fn slash_label(cmd: &SlashCommand) -> String {
    if cmd.hint.is_empty() {
        format!("/{}", cmd.name)
    } else {
        format!("/{} {}", cmd.name, cmd.hint)
    }
}

pub(crate) fn render_notice(frame: &mut Frame<'_>, area: Rect, body: &str, theme: &Theme) {
    let inner = inset(area);
    let lines: Vec<Line> = body
        .lines()
        .map(|line| {
            Line::from(vec![
                Span::styled("  ", theme.fg(theme.sage)),
                Span::styled(line.to_owned(), theme.dim()),
            ])
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.glass)),
        inner,
    );
}

pub(super) fn render_scrollable_notice(
    frame: &mut Frame<'_>,
    area: Rect,
    body: &str,
    theme: &Theme,
    state: &SidebarState,
) {
    if *state.notice_body.borrow() != body {
        *state.notice_body.borrow_mut() = body.to_owned();
        state.notice_scroll.set(0);
    }
    let inner = inset(area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let mut lines = Vec::new();
    for line in body.lines() {
        let mut current = String::new();
        let mut width = 0;
        for ch in line.chars() {
            let cells = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if width + cells > inner.width as usize && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                width = 0;
            }
            current.push(ch);
            width += cells;
        }
        lines.push(current);
    }
    let capacity = inner.height.saturating_sub(1) as usize;
    let max = lines.len().saturating_sub(capacity);
    state.notice_max.set(max);
    let offset = state.notice_scroll.get().min(max);
    state.notice_scroll.set(offset);
    let visible = lines
        .iter()
        .skip(offset)
        .take(capacity)
        .map(|line| Line::styled(line.clone(), theme.dim()))
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(visible).style(Style::default().bg(theme.glass)),
        Rect::new(inner.x, inner.y, inner.width, capacity as u16),
    );
    frame.render_widget(
        Paragraph::new(format!("{}/{} PgUp/PgDn · Esc", offset + 1, max + 1)).style(theme.dim()),
        Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
    );
}
