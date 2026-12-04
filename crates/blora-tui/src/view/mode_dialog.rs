// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::{HitMap, dialog_render::paint_dialog_frame, geometry::dialog_outer};
use blora_types::Mode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

#[derive(Clone, Debug)]
pub struct ModeMenu {
    pub selected: usize,
    pub fullscreen: bool,
    pub minimized: bool,
}

impl ModeMenu {
    pub fn move_selection(&mut self, down: bool) {
        let maximum = MODE_OPTIONS.len().saturating_sub(1);
        self.selected = if down {
            self.selected.saturating_add(1).min(maximum)
        } else {
            self.selected.min(maximum).saturating_sub(1)
        };
    }

    pub fn select(&mut self, index: usize) {
        self.selected = index.min(MODE_OPTIONS.len().saturating_sub(1));
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ModeOption {
    pub mode: Mode,
    pub title: &'static str,
    pub description: &'static str,
}

pub const MODE_OPTIONS: [ModeOption; 4] = [
    ModeOption {
        mode: Mode::Code,
        title: "Code · 编码",
        description: "读改代码、运行测试与 Git，像结对工程师一样完成开发任务。",
    },
    ModeOption {
        mode: Mode::Work,
        title: "Work · 工作产出",
        description: "联网调研、读取 PDF/Office 文档，产出报告、表格等成果文件。",
    },
    ModeOption {
        mode: Mode::Agent,
        title: "Agent · 自主助理",
        description: "端到端推进目标，委派与定时执行，自动沉淀技能、记忆并检索历史。",
    },
    ModeOption {
        mode: Mode::Imagine,
        title: "Imagine",
        description: "根据描述生成图片，并保存在工作区。",
    },
];

pub(super) fn render_mode_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    menu: &ModeMenu,
    pointer: Option<(u16, u16)>,
    theme: &crate::theme::Theme,
) -> HitMap {
    let mut hits = HitMap {
        modal: true,
        ..HitMap::default()
    };
    let menu_width = 58u16.min(area.width.saturating_sub(4));
    let menu_height = (MODE_OPTIONS.len() as u16 * 3 + 4).min(area.height.saturating_sub(4));
    let Some(menu_area) = dialog_outer(
        area,
        menu_width,
        menu_height,
        menu.fullscreen,
        menu.minimized,
    ) else {
        return hits;
    };
    let mut dialog_hits = HitMap::default();
    let inner = paint_dialog_frame(
        frame,
        menu_area,
        &crate::i18n::tr("dialog.mode", "运行模式"),
        pointer,
        theme,
        &mut dialog_hits,
    );
    let [_, body, hint_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(inner);
    hits.traffic_lights = dialog_hits.traffic_lights;
    hits.modal_area = dialog_hits.modal_area;
    if menu.minimized {
        return hits;
    }
    let rows = super::composer::split_n_rows(body, MODE_OPTIONS.len() as u16);
    for (index, option) in MODE_OPTIONS.iter().enumerate() {
        if let Some(rect) = rows.get(index).copied() {
            hits.mode_rows.push((rect, index));
            let selected = index == menu.selected;
            if selected {
                frame.render_widget(
                    Block::default().style(Style::default().bg(theme.bg_select)),
                    rect,
                );
            }
            let marker = if selected { "❯ " } else { "  " };
            let line = Line::from(vec![
                Span::styled(marker, theme.fg(theme.rose)),
                Span::styled(
                    option.title,
                    theme.fg(theme.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ", theme.mute()),
                Span::styled(option.description, theme.mute()),
            ]);
            frame.render_widget(Paragraph::new(line).style(theme.base()), rect);
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            crate::i18n::tr(
                "hint.select_confirm_close",
                "↑/↓ 选择 · Enter 确认 · Esc 关闭",
            ),
            theme.mute(),
        )))
        .style(theme.base()),
        hint_row,
    );
    hits
}

#[cfg(test)]
mod tests {
    use super::ModeMenu;

    #[test]
    fn mode_menu_navigation_clamps_and_selects_rows() {
        let mut menu = ModeMenu {
            selected: usize::MAX,
            fullscreen: false,
            minimized: false,
        };
        menu.move_selection(true);
        assert_eq!(menu.selected, 3);
        menu.move_selection(true);
        assert_eq!(menu.selected, 3);
        menu.select(usize::MAX);
        assert_eq!(menu.selected, 3);
        menu.move_selection(false);
        assert_eq!(menu.selected, 2);
    }
}
