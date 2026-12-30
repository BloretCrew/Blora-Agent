// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Provider-facing schemas for desktop and browser automation tools.

use crate::ToolSpec;
use serde_json::json;

pub(super) fn computer() -> ToolSpec {
    ToolSpec {
        name: "computer",
        description: "Control the desktop through platform tools. Actions: screenshot, click, move, type, key, scroll, wait. Disabled unless BLORA_COMPUTER_USE=1; screenshots return images.",
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["screenshot", "click", "move", "type", "key", "scroll", "wait"]},
                "x": {"type": "integer", "minimum": 0},
                "y": {"type": "integer", "minimum": 0},
                "text": {"type": "string"},
                "key": {"type": "string"},
                "amount": {"type": "integer"}
            },
            "required": ["action"]
        }),
        read_only: false,
    }
}

pub(super) fn browser() -> ToolSpec {
    ToolSpec {
        name: "browser",
        description: "Drive the session's shared Chrome/Chromium through CDP. Actions: open/navigate, snapshot, click, dblclick, hover, drag, type, press, scroll, screenshot, evaluate, console, diagnostics, performance, dialog, wait_for, back, forward, reload, list, close, set_viewport, point, edits, ack_edits, edit, trace, tab. console/diagnostics expose captured console logs, uncaught exceptions, browser log entries, failed HTTP requests, and performance metrics; use since/limit/kinds to narrow. Use snapshot to get element refs, then click/type with ref. edits/trace expose the human's visual edits and recorded actions in the same browser.",
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["open", "navigate", "snapshot", "click", "dblclick", "hover", "drag", "type", "press", "scroll", "screenshot", "evaluate", "console", "diagnostics", "performance", "dialog", "wait_for", "back", "forward", "reload", "list", "close", "set_viewport", "point", "edits", "ack_edits", "edit", "trace", "tab"]},
                "url": {"type": "string"},
                "selector": {"type": "string"},
                "ref": {"type": "string"},
                "text": {"type": "string"},
                "key": {"type": "string"},
                "x": {"type": "integer"},
                "y": {"type": "integer"},
                "full_page": {"type": "boolean"},
                "expression": {"type": "string"},
                "accept": {"type": "boolean"},
                "prompt_text": {"type": "string"},
                "params": {"type": "object", "description": "Action-specific parameters; tab uses {op: new|switch|close|list, url?, tab_id?}."},
                "width": {"type": "integer", "minimum": 200, "maximum": 4000},
                "height": {"type": "integer", "minimum": 200, "maximum": 4000},
                "label": {"type": "string"},
                "op": {"type": "object"},
                "ids": {"type": "array", "items": {"type": "string"}},
                "status": {"type": "string", "enum": ["applied", "rejected"]},
                "note": {"type": "string"},
                "since": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                "kinds": {"type": "array", "items": {"type": "string"}},
                "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 120}
            },
            "required": ["action"]
        }),
        read_only: false,
    }
}

#[cfg(test)]
mod tests {
    use super::{browser, computer};

    #[test]
    fn automation_schemas_keep_catalog_order_and_mutability() {
        let tools = [computer(), browser()];
        assert_eq!(
            tools.iter().map(|tool| tool.name).collect::<Vec<_>>(),
            ["computer", "browser"]
        );
        assert!(tools.iter().all(|tool| !tool.read_only));
        assert_eq!(
            tools[0].parameters["properties"]["action"]["enum"][0],
            "screenshot"
        );
        assert_eq!(
            tools[1].parameters["properties"]["action"]["enum"][0],
            "open"
        );
        let actions = tools[1].parameters["properties"]["action"]["enum"]
            .as_array()
            .expect("browser actions");
        for action in ["console", "diagnostics", "performance"] {
            assert!(
                actions.iter().any(|value| value.as_str() == Some(action)),
                "missing browser action {action}"
            );
        }
    }
}
