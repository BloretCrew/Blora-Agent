// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Plain-text fallback for surfaces that cannot render the components.

use crate::ast::Program;
use crate::eval::{self, EvalError, State};
use crate::value::{Node, Value};

/// Evaluate `program` at its default state and flatten it to readable text.
pub fn fallback_text(program: &Program) -> Result<String, EvalError> {
    fallback_text_with_state(program, &State::new())
}

/// Like [`fallback_text`], starting from `state` (for example a client's
/// saved values).
pub fn fallback_text_with_state(program: &Program, state: &State) -> Result<String, EvalError> {
    let output = eval::evaluate_with_state(program, state, 1)?;
    Ok(render_root(&output.root))
}

fn render_root(root: &Option<Value>) -> String {
    match root {
        Some(Value::Node(node)) => render_node(node),
        Some(other) => other.display(),
        None => String::new(),
    }
}

fn render_node(node: &Node) -> String {
    let arg = |index: usize| node.args.get(index);
    let text_arg = |index: usize| arg(index).map(Value::display).unwrap_or_default();
    let children = |index: usize| -> String {
        match arg(index) {
            Some(Value::List(items)) => items
                .iter()
                .map(render_value_block)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
            Some(Value::Node(child)) => render_node(child),
            Some(other) => other.display(),
            None => String::new(),
        }
    };
    let inline_children = |index: usize| -> String {
        match arg(index) {
            Some(Value::List(items)) => items
                .iter()
                .map(render_value_inline)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("  "),
            Some(other) => render_value_inline(other),
            None => String::new(),
        }
    };
    match node.name.as_str() {
        "Col" | "Card" | "Form" | "Carousel" => children(0),
        "Row" => inline_children(0),
        "Box" => {
            let horizontal = matches!(arg(1), Some(Value::Str(dir)) if dir == "row");
            if horizontal {
                inline_children(0)
            } else {
                children(0)
            }
        }
        "Grid" => children(0),
        "Popover" => {
            let trigger = render_value_inline(arg(0).unwrap_or(&Value::Null));
            let content = render_value_block(arg(1).unwrap_or(&Value::Null));
            format!("{trigger} ({content})")
        }
        "Divider" => "────────".to_owned(),
        "Spacer" => String::new(),
        "Title" => text_arg(0),
        "Text" => render_text(0, node),
        "Caption" | "Label" => text_arg(0),
        "Badge" => format!("[{}]", text_arg(0)),
        "Link" => format!("{} ({})", text_arg(0), text_arg(1)),
        "List" => render_list(node),
        "ListItem" => render_list_item(node),
        "Markdown" => text_arg(0),
        "Quote" => {
            let mut lines: Vec<String> = text_arg(0)
                .lines()
                .map(|line| format!("> {line}"))
                .collect();
            if let Some(source) = arg(1).map(Value::display).filter(|s| !s.is_empty()) {
                lines.push(format!("> — {source}"));
            }
            lines.join("\n")
        }
        "Code" => format!("```\n{}\n```", text_arg(0)),
        "Button" => format!("[{}]", text_arg(0)),
        "Pressable" => children(0),
        "Input" | "TextArea" | "Select" | "SegmentedControl" => {
            let label = text_arg(1);
            let value = arg(0).map(Value::display).unwrap_or_default();
            if label.is_empty() {
                value
            } else {
                format!("{label}: {value}")
            }
        }
        "Slider" => {
            let label = text_arg(4);
            let value = arg(0).map(Value::display).unwrap_or_default();
            let unit = text_arg(5);
            if label.is_empty() {
                format!("{value}{unit}")
            } else {
                format!("{label}: {value}{unit}")
            }
        }
        "Switch" => {
            let on = matches!(arg(0), Some(Value::Bool(true))) || arg(0).is_some_and(Value::truthy);
            format!("{}: {}", text_arg(1), if on { "开" } else { "关" })
        }
        "Checkbox" => {
            let checked =
                matches!(arg(0), Some(Value::Bool(true))) || arg(0).is_some_and(Value::truthy);
            format!("[{}] {}", if checked { "x" } else { " " }, text_arg(1))
        }
        "RadioGroup" => {
            let label = text_arg(2);
            let selected = arg(0).map(Value::display).unwrap_or_default();
            let options = arg(1)
                .and_then(|value| match value {
                    Value::List(items) => Some(items.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let rendered = options
                .iter()
                .map(|option| {
                    let option_value = option_value(option);
                    let option_label = option
                        .get("label")
                        .as_str()
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| option_value.clone());
                    if option_value == selected {
                        format!("◉ {option_label}")
                    } else {
                        format!("○ {option_label}")
                    }
                })
                .collect::<Vec<_>>()
                .join("  ");
            if label.is_empty() {
                rendered
            } else {
                format!("{label}: {rendered}")
            }
        }
        "DatePicker" => {
            let label = text_arg(1);
            let value = text_arg(0);
            if label.is_empty() {
                value
            } else {
                format!("{label}: {value}")
            }
        }
        "Timer" => {
            let label = text_arg(1);
            let seconds = arg(0).and_then(Value::as_num).unwrap_or(0.0);
            if label.is_empty() {
                format!("{} 秒", seconds.max(0.0).round() as i64)
            } else {
                format!("{label}: {} 秒", seconds.max(0.0).round() as i64)
            }
        }
        "Image" => format!("[图片: {}]", text_arg(1)),
        "Icon" => String::new(),
        "Table" => render_table(node),
        "Chart" => render_chart(node),
        "Flashcard" => {
            let front = render_value_inline(arg(0).unwrap_or(&Value::Null));
            let back = render_value_inline(arg(1).unwrap_or(&Value::Null));
            format!("{front} / {back}")
        }
        "Celebration" => {
            if arg(0).is_some_and(Value::truthy) {
                "🎉".to_owned()
            } else {
                String::new()
            }
        }
        "Svg" => text_arg(2),
        other if crate::registry::component(other).is_some_and(|spec| spec.is_drawing) => {
            String::new()
        }
        other => format!("[{other}]"),
    }
}

fn render_text(index: usize, node: &Node) -> String {
    match node.args.get(index) {
        Some(Value::List(items)) => items
            .iter()
            .map(|item| match item {
                Value::Str(text) => text.clone(),
                Value::Node(child) => render_node(child),
                other => other.display(),
            })
            .collect::<Vec<_>>()
            .join(""),
        Some(other) => other.display(),
        None => String::new(),
    }
}

fn render_list(node: &Node) -> String {
    let variant = match node.args.get(1) {
        Some(Value::Str(value)) => value.as_str(),
        _ => "bullet",
    };
    let items = match node.args.first() {
        Some(Value::List(items)) => items.clone(),
        _ => Vec::new(),
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let body = match item {
                Value::Node(child) if child.name == "ListItem" => render_list_item(child),
                Value::Node(child) => render_node(child),
                other => other.display(),
            };
            match variant {
                "number" => format!("{}. {body}", index + 1),
                "timeline" => format!("• {body}"),
                _ => format!("- {body}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_list_item(node: &Node) -> String {
    let text = node
        .args
        .first()
        .map(render_value_inline)
        .unwrap_or_default();
    match node
        .args
        .get(1)
        .map(Value::display)
        .filter(|s| !s.is_empty())
    {
        Some(detail) => format!("{text} — {detail}"),
        None => text,
    }
}

fn render_table(node: &Node) -> String {
    let columns: Vec<String> = match node.args.first() {
        Some(Value::List(items)) => items.iter().map(Value::display).collect(),
        _ => Vec::new(),
    };
    let rows: Vec<Vec<String>> = match node.args.get(1) {
        Some(Value::List(items)) => items
            .iter()
            .map(|row| match row {
                Value::List(cells) => cells.iter().map(cell_text).collect(),
                other => vec![cell_text(other)],
            })
            .collect(),
        _ => Vec::new(),
    };
    ascii_table(&columns, &rows)
}

fn render_chart(node: &Node) -> String {
    let kind = match node.args.first() {
        Some(Value::Str(value)) => value.clone(),
        _ => "bar".to_owned(),
    };
    let data = match node.args.get(1) {
        Some(Value::List(items)) => items.clone(),
        _ => Vec::new(),
    };
    let x_key = match node.args.get(2) {
        Some(Value::Str(value)) => value.clone(),
        _ => String::new(),
    };
    let series: Vec<String> = match node.args.get(3) {
        Some(Value::List(items)) => items.iter().map(Value::display).collect(),
        _ => Vec::new(),
    };
    let x_key = if x_key.is_empty() {
        data.first()
            .and_then(|row| match row {
                Value::Obj(fields) => fields.first().map(|(key, _)| key.clone()),
                _ => None,
            })
            .unwrap_or_default()
    } else {
        x_key
    };
    let series = if series.is_empty() {
        data.first()
            .and_then(|row| match row {
                Value::Obj(fields) => Some(
                    fields
                        .iter()
                        .filter(|(key, value)| key != &x_key && value.as_num().is_some())
                        .map(|(key, _)| key.clone())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    } else {
        series
    };
    if data.is_empty() || series.is_empty() {
        return format!("[图表: {kind}]");
    }
    let mut columns = vec![x_key.clone()];
    columns.extend(series.iter().cloned());
    let rows: Vec<Vec<String>> = data
        .iter()
        .map(|row| {
            let mut cells = vec![row.get(&x_key).display()];
            for key in &series {
                cells.push(row.get(key).display());
            }
            cells
        })
        .collect();
    ascii_table(&columns, &rows)
}

fn cell_text(value: &Value) -> String {
    match value {
        Value::Node(node) => render_node(node),
        other => other.display(),
    }
}

fn option_value(option: &Value) -> String {
    match option {
        Value::Str(value) => value.clone(),
        Value::Obj(_) => option.get("value").display(),
        other => other.display(),
    }
}

fn render_value_block(value: &Value) -> String {
    match value {
        Value::Node(node) => render_node(node),
        Value::List(items) => items
            .iter()
            .map(render_value_block)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.display(),
    }
}

fn render_value_inline(value: &Value) -> String {
    match value {
        Value::Node(node) => render_node(node),
        Value::List(items) => items
            .iter()
            .map(render_value_inline)
            .collect::<Vec<_>>()
            .join(""),
        other => other.display(),
    }
}

/// Render a small text table with box-drawing borders.
#[must_use]
pub fn ascii_table(columns: &[String], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = columns.iter().map(|cell| display_width(cell)).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if index < widths.len() || widths.len() < row.len() {
                if index >= widths.len() {
                    widths.push(0);
                }
                widths[index] = widths[index].max(display_width(cell));
            }
        }
    }
    if widths.is_empty() {
        return String::new();
    }
    let border = |left: &str, mid: &str, right: &str| -> String {
        let parts: Vec<String> = widths.iter().map(|width| "─".repeat(width + 2)).collect();
        format!("{left}{}{right}", parts.join(mid))
    };
    let render_row = |cells: &[String]| -> String {
        let mut out = String::from("│");
        for (index, width) in widths.iter().enumerate() {
            let cell = cells.get(index).map_or("", String::as_str);
            let pad = width.saturating_sub(display_width(cell));
            out.push(' ');
            out.push_str(cell);
            out.push_str(&" ".repeat(pad));
            out.push(' ');
            out.push('│');
        }
        out
    };
    let mut lines = Vec::new();
    lines.push(border("┌", "┬", "┐"));
    let header: Vec<String> = columns.to_vec();
    lines.push(render_row(&header));
    lines.push(border("├", "┼", "┤"));
    for row in rows {
        let cells: Vec<String> = row.iter().map(|cell| cell.replace('\n', " ")).collect();
        lines.push(render_row(&cells));
    }
    lines.push(border("└", "┴", "┘"));
    lines.join("\n")
}

fn display_width(text: &str) -> usize {
    text.chars()
        .map(|ch| if ch.is_ascii() { 1 } else { 2 })
        .sum()
}
