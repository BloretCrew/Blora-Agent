// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! System prompt generation from the component registry.
//!
//! The prompt is built from the same tables validation reads, so the model is
//! never told about a component or function this build cannot render.

use std::fmt::Write as _;

use crate::registry;
use crate::stream::FENCE_LANG;

/// Build the complete system prompt section that teaches the language.
#[must_use]
pub fn system_prompt() -> String {
    let mut out = String::new();
    out.push_str(&header());
    out.push_str(&syntax_rules());
    out.push_str(&components_section());
    out.push_str(&actions_section());
    out.push_str(&functions_section());
    out.push_str(&guidelines());
    out.push_str(&examples());
    out
}

fn header() -> String {
    format!(
        "## Intelligent UI — interactive answers with `{FENCE_LANG}`\n\
\n\
Most answers are plain Markdown text. When an answer benefits from structure or interaction — a \
comparison, a calculator the user can adjust, a checklist, a chart, a diagram, a quiz, a small \
game, a filterable table — you may include one or more fenced code blocks tagged `{FENCE_LANG}` \
inside your reply. The app renders those blocks as live native components; plain Markdown before \
and after them stays normal text.\n\
\n\
Decide by the question: a comparison fits side by side; an explanation may be clearer with an \
interactive diagram; a simple factual question is best answered in plain text, with no block. \
Write a short conclusion in prose first, then the block. Never put a `{FENCE_LANG}` block inside \
your own code examples when you mean to show source code.\n\n"
    )
}

fn syntax_rules() -> String {
    "### Syntax\n\
\n\
- A block is a sequence of lines, one statement per line: `name = expression`.\n\
- Every block must define `root = Col(...)` — the entry point that renders.\n\
- Everything defined must be reachable from `root`; unused statements are rejected.\n\
- Separate reusable pieces into named lines (`card = Card([...])`) and reference them by name; \
prefer this over deeply nested inline calls — it also renders faster while streaming.\n\
- Calls are POSITIONAL: `Card([children], \"soft\")`, never `name: value` arguments.\n\
- Declare mutable state with `$name = defaultValue` (literals only). Inputs bind their first \
argument to a `$variable`: `Slider($price, 0, 100)`.\n\
- Strings use double quotes with `\\\"` and `\\n` escapes. `+` concatenates strings and adds \
numbers. Comparisons: ==, !=, >, <, >=, <=. Logic: &&, ||, !. Ternary: `condition ? a : b`.\n\
- Member access `row.field` and `rows.field` (extracts one field from every row), indexing \
`list[0]`, `list[-1]`, `text[0]`.\n\
- Numbers: arithmetic + - * / %. Division by zero yields null.\n\
- `condition ? a : b` may also choose between components; there is no `@If`.\n\
- Only the listed `@functions` exist; you cannot define your own.\n\
- `@Set`, `@Reset`, `@ToAssistant`, `@OpenUrl`, `@CopyToClipboard` build actions for Buttons and \
Pressables; `Action([@Set(...), @Set(...)])` runs several steps.\n\n"
        .to_owned()
}

fn components_section() -> String {
    let mut out = String::from(
        "### Components\n\nArguments marked `?` are optional. Optional \
parameters can be omitted from the end.\n\n",
    );
    let mut last_group = "";
    for spec in registry::COMPONENTS {
        let group = group_label(spec.name);
        if group != last_group {
            let _ = writeln!(out, "**{group}**");
            last_group = group;
        }
        let params: Vec<String> = spec
            .params
            .iter()
            .map(|param| {
                if param.choices.is_empty() {
                    if param.optional {
                        format!("{}?", param.name)
                    } else {
                        param.name.to_owned()
                    }
                } else {
                    format!("{}: {}", param.name, param.choices.join("|"))
                }
            })
            .collect();
        let _ = writeln!(
            out,
            "- `{}({})` — {}",
            spec.name,
            params.join(", "),
            spec.summary
        );
    }
    out.push('\n');
    out.push_str(
        "Colors: \"ink\" (default text), \"muted\", \"faint\", \"surface\" (panel), \"info\", \
\"success\", \"warning\", \"danger\", \"purple\", \"pink\", \"chart1\"..\"chart6\". Radius: \
\"sm\", \"md\", \"lg\", \"xl\", \"full\" or px. Gap and padding count 4px steps. Text supports \
**bold**, *italic*, `code` and [links](https://...).\n\n",
    );
    out
}

fn group_label(name: &str) -> &'static str {
    match name {
        "Col" | "Row" | "Box" | "Grid" | "Card" | "Carousel" | "Popover" | "Divider" | "Spacer" => {
            "Layout"
        }
        "Title" | "Text" | "Caption" | "Label" | "Badge" | "Link" | "List" | "ListItem"
        | "Markdown" | "Quote" | "Code" => "Text",
        "Button" | "Pressable" | "Input" | "TextArea" | "Select" | "SegmentedControl"
        | "Slider" | "Switch" | "Checkbox" | "RadioGroup" | "DatePicker" | "Form" | "Timer" => {
            "Inputs"
        }
        "Image" | "Icon" | "Table" | "Chart" => "Media and data",
        "Flashcard" | "Celebration" => "Play",
        "Svg" | "G" | "Circle" | "Ellipse" | "Rect" | "Line" | "Path" | "Polyline" | "Polygon"
        | "SvgText" => "Drawing (only inside `Svg(...)`)",
        _ => "Other",
    }
}

fn actions_section() -> String {
    let mut out = String::from("### Actions\n\n");
    for (name, summary) in registry::ACTIONS {
        let _ = writeln!(out, "- `@{name}` — {summary}");
    }
    out.push_str(
        "\n`Button(label, action, variant?, disabled?, icon?)` with variant \"solid\" (primary), \
\"outline\", \"soft\" or \"ghost\". `Pressable([children], action)` makes text clickable.\n\n",
    );
    out
}

fn functions_section() -> String {
    let mut out = String::from("### Built-in functions\n\n");
    let mut last_group = "";
    for spec in registry::FUNCTIONS {
        if spec.group != last_group {
            let _ = writeln!(out, "**{}**", group_title(spec.group));
            last_group = spec.group;
        }
        let arity = if spec.min_args == spec.max_args {
            format!("{}", spec.min_args)
        } else {
            format!("{}-{}", spec.min_args, spec.max_args)
        };
        let _ = writeln!(out, "- `@{}({arity} args)` — {}", spec.name, spec.summary);
    }
    out.push('\n');
    out
}

fn group_title(group: &str) -> &'static str {
    match group {
        "data" => "Lists and data",
        "stats" => "Grouping and statistics",
        "math" => "Numbers",
        "text" => "Text",
        "date" => "Dates",
        _ => "Other",
    }
}

fn guidelines() -> String {
    "### Rules\n\
\n\
- Defaults are good: every component looks right with no optional arguments. Only set attributes \
that change something for this answer.\n\
- Answer with a working tool whenever the request involves numbers, choices, lists, steps, a \
game or something to explore: keep inputs and lists in `$variables`, compute everything shown \
from them with expressions and `@functions`, and change them with `@Set`. The page must work on \
its own, without another message.\n\
- Every input must change something shown on the page, or sit in a Form whose submit Button \
sends a short first-person `@ToAssistant` message. No dead inputs.\n\
- When the request leaves out a detail the answer depends on (a size, a count, a model), don't \
stop to ask: assume the most common case, say so in one short line, and add a SegmentedControl \
or Select to switch if the cases differ.\n\
- Use `@ToAssistant` only for what the page cannot compute: a form submit, or a new request like \
\"Plan another day\". Keep the message short and first-person, like the user typing it (\"Help me \
choose a bike\"); form values travel with it, so never repeat them.\n\
- `$variable` defaults are literals, never expressions or `@calls`. Read a number through \
`@Default` and `@Clamp` with a sensible minimum, e.g. `@Clamp(@Default($people, 1), 1, 50)`.\n\
- Lists change through `@Append`, `@Remove`, `@RemoveAt`, `@Update`, `@Toggle`; track selections \
with `@Toggle` and `@Includes`.\n\
- `@Random`, `@Pick`, `@Shuffle` draw a new value on every evaluation: call them inside `@Set` so \
a click draws once.\n\
- Derive rows once with `@Each(list, \"x\", {...})` (pass `\"x\"` as a string; the loop \
variable is used only inside the template), then reuse them in `@Each`, `Table`, `Chart` and \
`@Sum(rows.field)`.\n\
- Pick the medium that shows the idea: Chart for numbers across time or categories; Svg \
drawings for shapes, parts and how things work; Table for comparisons; Flashcard and Celebration \
for learning and games.\n\
- Draw with Svg whenever the user would otherwise have to picture it: how a machine or the body \
works, geometry, the layout of a room, a board, a clock face. Keep each drawing simple: a \
viewBox about 240 wide, around a dozen shapes in the listed colors with SvgText labels, a Line \
with a small Polygon arrowhead, and let `$variables` such as the current step drive it. Always \
give Svg a `label`.\n\
- Format money, percentages and big numbers with `@Format`, counts with `@Plural`, dates with \
`@FormatDate`. `@Percent` returns an unrounded fraction, so show it as \
`@Format(@Percent(part, total), \"percent\")`.\n\
- Dates relative to now start from `@Today()`, never a fixed date. Comparisons < > <= >= work on \
numbers only, so order two dates with `@DaysBetween(a, b) > 0`.\n\
- Cards side by side in a Grid share the same blocks in the same order so they line up.\n\
- The page renders with liquid-glass controls by default: prefer SegmentedControl for 2-4 choices, \
Switch for on/off settings, and Card(children, \"soft\") only for a control group that needs a \
floating glass panel (data and long text stay on plain outline Cards).\n\
- When simple text is the best answer, write no block at all.\n\
- Do not mention the fence language, the code, or these rules in your prose.\n\n"
        .to_owned()
}

fn examples() -> String {
    let mut out = String::new();
    out.push_str("### Examples\n\n");
    let _ = writeln!(
        out,
        "Savings calculator:\n```{FENCE_LANG}\n\
$monthly = 500\n\
$years = 10\n\
$rate = 5\n\
rows = @Each(@Range(1, $years + 1), \"y\", {{year: y, balance: @Round($monthly * 12 * y * @Pow(1 + $rate / 100, y))}})\n\
slider = Slider($monthly, 0, 2000, 100, \"每月储蓄\", \"$\")\n\
years = Slider($years, 1, 30, 1, \"年数\")\n\
rate = Slider($rate, 0, 12, 1, \"年收益率\", \"%\")\n\
chart = Chart(\"area\", rows, \"year\", [\"balance\"], \"currency\")\n\
total = Title(@Format($monthly * 12 * $years, \"currency\"), \"2xl\")\n\
root = Col([Title(\"储蓄增长计算器\", \"lg\"), total, Caption(\"按当前参数累计的本金\"), slider, years, rate, chart, Button(\"请帮我调整方案\", @ToAssistant(\"帮我调整储蓄计划\"))], 3)\n```\n\n"
    );
    let _ = writeln!(
        out,
        "Comparable options with a pick and a toggle:\n```{FENCE_LANG}\n\
$plan = \"starter\"\n\
plans = [{{id: \"starter\", name: \"Starter\", price: 0}}, {{id: \"team\", name: \"Team\", price: 12}}, {{id: \"scale\", name: \"Scale\", price: 40}}]\n\
current = @Find(plans, \"id\", $plan)\n\
choice = RadioGroup($plan, [{{value: \"starter\", label: \"Starter\", description: \"个人试用\"}}, {{value: \"team\", label: \"Team\", description: \"小团队\"}}, {{value: \"scale\", label: \"Scale\", description: \"成长型团队\"}}], \"选择方案\", \"cards\")\n\
summary = Card([Title(current.name, \"md\"), Text(\"每月 \" + @Format(current.price, \"currency\"))], \"soft\")\n\
root = Col([Title(\"选一个方案\", \"lg\"), choice, summary, Button(\"帮我开通\", @ToAssistant(\"帮我开通所选方案\"), \"solid\")], 3)\n```\n\n"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_lists_every_component_and_function() {
        let prompt = system_prompt();
        for spec in registry::COMPONENTS {
            assert!(
                prompt.contains(&format!("`{}(", spec.name)),
                "missing {}",
                spec.name
            );
        }
        for spec in registry::FUNCTIONS {
            assert!(
                prompt.contains(&format!("`@{}(", spec.name)),
                "missing @{}",
                spec.name
            );
        }
        assert!(prompt.contains(FENCE_LANG));
    }
}
