// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Plan checklist and subagent status shown just above the composer.

use super::*;
use blora_session::{PlanStepView, SessionProjection, SubagentView};

const MAX_PLAN_STEPS: usize = 6;
const MAX_SUBAGENT_ROWS: usize = 8;

fn is_running_subagent(status: &str) -> bool {
    status == "running"
}

fn subagent_status_label(status: &str) -> String {
    let (key, fallback) = match status {
        "running" => ("presence.status.running", "运行中"),
        "completed" => ("presence.status.completed", "已完成"),
        "failed" => ("presence.status.failed", "失败"),
        "cancelled" => ("presence.status.cancelled", "已取消"),
        "interrupted" => ("presence.status.interrupted", "已中断"),
        other => return other.to_owned(),
    };
    i18n::tr(key, fallback)
}

#[derive(Clone)]
enum PresenceEntry<'a> {
    PlanHeader {
        done: usize,
        total: usize,
        active: bool,
    },
    PlanStep(&'a PlanStepView, bool),
    SubagentHeader {
        running: usize,
        total: usize,
    },
    Subagent(&'a SubagentView),
    PlanNote(&'a str),
}

fn ordered_entries(projection: &SessionProjection) -> Vec<PresenceEntry<'_>> {
    let mut out = Vec::new();
    let note = projection
        .plan_note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty());
    let plan = &projection.plan;
    if !plan.is_empty() || note.is_some() {
        let done = plan.iter().filter(|step| step.status == "done").count();
        let active = plan.iter().any(|step| step.status == "in_progress");
        out.push(PresenceEntry::PlanHeader {
            done,
            total: plan.len(),
            active,
        });
        let shown = plan.len().min(MAX_PLAN_STEPS);
        let current = plan
            .iter()
            .position(|step| step.status == "in_progress")
            .or_else(|| plan.iter().position(|step| step.status == "pending"))
            .filter(|position| *position < shown);
        if let Some(position) = current {
            out.push(PresenceEntry::PlanStep(&plan[position], true));
        }
        for (index, step) in plan.iter().take(shown).enumerate() {
            if Some(index) != current {
                out.push(PresenceEntry::PlanStep(step, false));
            }
        }
    }
    let subagents = &projection.subagents;
    if !subagents.is_empty() {
        let running = subagents
            .iter()
            .filter(|item| is_running_subagent(&item.status))
            .count();
        out.push(PresenceEntry::SubagentHeader {
            running,
            total: subagents.len(),
        });
        for item in subagents
            .iter()
            .filter(|item| is_running_subagent(&item.status))
            .take(MAX_SUBAGENT_ROWS)
        {
            out.push(PresenceEntry::Subagent(item));
        }
        for item in subagents
            .iter()
            .filter(|item| !is_running_subagent(&item.status))
            .take(MAX_SUBAGENT_ROWS)
        {
            out.push(PresenceEntry::Subagent(item));
        }
    }
    if let Some(note) = note {
        out.push(PresenceEntry::PlanNote(note));
    }
    out
}

fn presence_budget(model: &FrameModel<'_>, area_height: u16, terminal_width: u16) -> u16 {
    if model.settings_dialog.is_some() || area_height < 14 || terminal_width < 50 {
        return 0;
    }
    if area_height < 22 || terminal_width < 80 {
        3
    } else {
        6
    }
}

pub(super) fn presence_height(
    model: &FrameModel<'_>,
    area_height: u16,
    terminal_width: u16,
) -> u16 {
    let budget = presence_budget(model, area_height, terminal_width);
    if budget == 0 {
        return 0;
    }
    let Some(projection) = model.projection else {
        return 0;
    };
    ordered_entries(projection).len().min(usize::from(budget)) as u16
}

fn entry_line<'a>(
    entry: &PresenceEntry<'_>,
    model: &FrameModel<'_>,
    theme: &Theme,
    width: usize,
) -> Line<'static> {
    let text_width = width.saturating_sub(2).max(1);
    let animating = model.running
        || model.projection.is_some_and(|projection| {
            projection
                .subagents
                .iter()
                .any(|item| is_running_subagent(&item.status))
        });
    match entry {
        PresenceEntry::PlanHeader {
            done,
            total,
            active,
        } => {
            let all_done = *total > 0 && *done == *total;
            let glyph = if *active && animating {
                spinner(model.tick)
            } else if all_done {
                '✓'
            } else {
                '≡'
            };
            let title = i18n::tr("presence.plan", "任务清单");
            let label = if *total > 0 {
                format!("{glyph} {title} {done}/{total}")
            } else {
                format!("{glyph} {title}")
            };
            let color = if all_done {
                theme.sage
            } else if *active {
                theme.amber
            } else {
                theme.text_dim
            };
            Line::from(Span::styled(
                ellipsize(&label, text_width),
                theme.fg(color).add_modifier(Modifier::BOLD),
            ))
        }
        PresenceEntry::PlanStep(step, current) => {
            let (glyph, color) = match step.status.as_str() {
                "done" => ('✓', theme.sage),
                "in_progress" => {
                    let glyph = if animating {
                        spinner(model.tick)
                    } else {
                        '◐'
                    };
                    (glyph, theme.amber)
                }
                _ => ('○', theme.text_mute),
            };
            let title = ellipsize(&sanitize_title(&step.title), text_width.saturating_sub(4));
            let mut style = theme.fg(color);
            if *current {
                style = style.add_modifier(Modifier::BOLD);
            }
            Line::from(vec![
                Span::styled(format!("  {glyph} "), theme.fg(color)),
                Span::styled(title, style),
            ])
        }
        PresenceEntry::SubagentHeader { running, total } => {
            let glyph = if *running > 0 {
                spinner(model.tick)
            } else if model
                .projection
                .is_some_and(|p| p.subagents.iter().all(|s| s.status == "completed"))
            {
                '✓'
            } else {
                '•'
            };
            let title = i18n::tr("presence.subagent", "子代理");
            let label = if *running > 0 {
                format!(
                    "{glyph} {title} {running}/{total} {}",
                    subagent_status_label("running")
                )
            } else {
                format!("{glyph} {title} {total}")
            };
            let color = if *running > 0 {
                theme.amber
            } else {
                theme.text_dim
            };
            Line::from(Span::styled(
                ellipsize(&label, text_width),
                theme.fg(color).add_modifier(Modifier::BOLD),
            ))
        }
        PresenceEntry::Subagent(item) => {
            let running = is_running_subagent(&item.status);
            let (glyph, color) = if running {
                (spinner(model.tick), theme.amber)
            } else {
                match item.status.as_str() {
                    "completed" => ('✓', theme.sage),
                    "cancelled" | "interrupted" => ('■', theme.rust),
                    _ => ('✕', theme.rust),
                }
            };
            let detail = if running {
                item.progress.as_deref()
            } else {
                item.summary.as_deref().or(item.progress.as_deref())
            }
            .map(|text| text.lines().next().unwrap_or("").trim())
            .filter(|text| !text.is_empty());
            let role = format!("subagent:{}", sanitize_title(&item.role));
            let status = subagent_status_label(&item.status);
            let head = format!("  {glyph} {role} {status}");
            let text = match detail {
                Some(detail) => format!("{head} · {detail}"),
                None => head,
            };
            Line::from(Span::styled(ellipsize(&text, text_width), theme.fg(color)))
        }
        PresenceEntry::PlanNote(note) => {
            let label = format!(
                "  {}: {}",
                i18n::tr("presence.plan_note", "备注"),
                sanitize_title(note)
            );
            Line::from(Span::styled(
                ellipsize(&label, text_width),
                theme.mute().add_modifier(Modifier::ITALIC),
            ))
        }
    }
}

pub(super) fn render_presence(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    theme: &Theme,
) {
    let Some(projection) = model.projection else {
        return;
    };
    let inner = inset(area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let budget = usize::from(inner.height);
    let entries = ordered_entries(projection);
    let total = entries.len();
    let width = usize::from(inner.width).max(1);
    let mut lines: Vec<Line<'static>> = entries
        .iter()
        .take(budget)
        .map(|entry| entry_line(entry, model, theme, width))
        .collect();
    if total > lines.len() {
        let hidden = total - lines.len();
        let more = format!(" … +{hidden}");
        if let Some(last) = lines.last_mut() {
            let used = last.width();
            let suffix_width = more.width();
            if used + suffix_width <= width {
                last.spans.push(Span::styled(more, theme.mute()));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines).style(theme.base()), inner);
}
