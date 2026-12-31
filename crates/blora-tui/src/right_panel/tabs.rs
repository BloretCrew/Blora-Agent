// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Action, SideChat, Tab, layout};
use crate::theme::Theme;
use ratatui::{Frame, layout::Rect, widgets::Paragraph};

pub(super) fn draw(
    frame: &mut Frame<'_>,
    tabs: &[Tab],
    active: Tab,
    _focused: bool,
    mobile: bool,
    inner: Rect,
    pointer: Option<(u16, u16)>,
    chat: Option<&SideChat>,
    theme: &Theme,
) -> Vec<(Rect, Action)> {
    let rects = if mobile {
        layout::tabs(
            Rect::new(
                inner.x + 1,
                inner.y,
                inner.width.saturating_sub(1),
                inner.height,
            ),
            tabs.len(),
        )
    } else {
        layout::tabs(inner, tabs.len())
    };
    let mut hits = Vec::with_capacity(tabs.len() * 2);
    let mut close_hits = Vec::new();
    for (tab, rect) in tabs.iter().zip(rects) {
        let selected = *tab == active;
        let hovered = layout::hovered(rect, pointer);
        let style = if selected {
            theme
                .fg(theme.text)
                .bg(theme.bg_raised)
                .add_modifier(ratatui::style::Modifier::BOLD)
        } else if hovered {
            theme.fg(theme.text).bg(theme.bg_select)
        } else {
            theme.fg(theme.text_dim)
        };
        let reserve = if mobile || *tab == Tab::Info { 0 } else { 2 };
        let icon = match tab {
            Tab::Info => "ⓘ ",
            Tab::Files => "▤ ",
            Tab::Terminal => ">_ ",
            Tab::Chat => "◉ ",
            Tab::Agents => "◈ ",
        };
        let raw_label = if *tab == Tab::Chat {
            chat.map(SideChat::title).unwrap_or_else(|| tab.label())
        } else {
            tab.label()
        };
        let label = if !mobile && rect.width >= 8 {
            format!("{icon}{raw_label}")
        } else {
            raw_label
        };
        frame.render_widget(
            Paragraph::new(layout::clip(
                &label,
                rect.width.saturating_sub(reserve) as usize,
            ))
            .style(style),
            rect,
        );
        hits.push((rect, Action::Tab(*tab)));
        if !mobile && *tab != Tab::Info && rect.width >= 2 && (selected || hovered) {
            let close = Rect::new(rect.right().saturating_sub(1), rect.y, 1, 1);
            frame.render_widget(Paragraph::new("×").style(style), close);
            close_hits.push((close, Action::Close(*tab)));
        }
    }
    if mobile && inner.width >= 4 {
        let close = Rect::new(inner.right().saturating_sub(2), inner.y, 2, 1);
        frame.render_widget(
            Paragraph::new(" ×").style(theme.fg(theme.rose).bg(theme.bg)),
            close,
        );
        close_hits.push((close, Action::CloseDrawer));
    }
    close_hits.reverse();
    close_hits.append(&mut hits);
    hits = close_hits;
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn close_hits_precede_tab_hits_and_remain_ordered_by_rendering() {
        let mut terminal = Terminal::new(TestBackend::new(30, 2)).unwrap();
        let theme = Theme::current();
        let tabs = [Tab::Info, Tab::Files, Tab::Chat];
        let mut hits = Vec::new();
        terminal
            .draw(|frame| {
                hits = draw(
                    frame,
                    &tabs,
                    Tab::Files,
                    true,
                    true,
                    Rect::new(0, 0, 24, 1),
                    None,
                    None,
                    &theme,
                );
            })
            .unwrap();

        assert_eq!(hits.len(), 4);
        assert!(matches!(hits[0].1, Action::CloseDrawer));
        assert!(matches!(hits[1].1, Action::Tab(Tab::Info)));
        assert!(matches!(hits[2].1, Action::Tab(Tab::Files)));
        assert!(matches!(hits[3].1, Action::Tab(Tab::Chat)));
        assert!(
            hits[1..]
                .iter()
                .all(|(rect, _)| rect.right() <= hits[0].0.x)
        );
    }
}
