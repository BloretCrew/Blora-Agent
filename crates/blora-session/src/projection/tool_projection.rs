// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Tool-call transcript projection from canonical tool events.

use super::*;
use crate::projection::run_projection::touch_run;
use crate::projection::transcript_projection::{compact_tool_args, find_tool_mut};

pub(super) fn apply_tool_event(
    projection: &mut SessionProjection,
    event: &EventEnvelope,
    payload: KnownPayload,
) -> Result<bool> {
    match payload {
        KnownPayload::ToolRequested(tool) => {
            let arguments = compact_tool_args(&tool.arguments);
            if let Some(TranscriptItem::Tool {
                status,
                arguments: slot,
                call_id,
                event_id,
                ..
            }) = find_tool_mut(projection, Some(&tool.tool), tool.call_id.as_deref())
            {
                *status = "requested".to_owned();
                if arguments.is_some() {
                    *slot = arguments;
                }
                if call_id.is_none() {
                    *call_id = tool.call_id;
                }
                *event_id = event.event_id.clone();
            } else {
                projection.transcript.push(TranscriptItem::Tool {
                    name: tool.tool,
                    status: "requested".to_owned(),
                    event_id: event.event_id.clone(),
                    arguments,
                    output: None,
                    call_id: tool.call_id,
                    attachments: Vec::new(),
                });
            }
            touch_run(projection, event)?;
        }
        KnownPayload::ToolStarted(tool) => {
            if let Some(TranscriptItem::Tool { status, .. }) = find_tool_mut(
                projection,
                Some(&tool.tool),
                event
                    .metadata
                    .get("external_call_id")
                    .and_then(|value| value.as_str()),
            ) {
                *status = "running".to_owned();
            }
            touch_run(projection, event)?;
        }
        KnownPayload::ToolOutput(output) => {
            if let Some(TranscriptItem::Tool {
                output: slot,
                status,
                attachments,
                ..
            }) = find_tool_mut(projection, None, output.call_id.as_deref())
            {
                *slot = Some(output.text);
                if !output.attachments.is_empty() {
                    attachments.clone_from(&output.attachments);
                }
                if status == "requested" {
                    *status = "running".to_owned();
                }
            } else {
                projection.transcript.push(TranscriptItem::Tool {
                    name: "tool".to_owned(),
                    status: "output".to_owned(),
                    event_id: event.event_id.clone(),
                    arguments: None,
                    output: Some(output.text),
                    call_id: output.call_id,
                    attachments: output.attachments,
                });
            }
            touch_run(projection, event)?;
        }
        KnownPayload::ToolCompleted(tool) => {
            let status = if tool.ok { "completed" } else { "failed" };
            if let Some(TranscriptItem::Tool {
                status: slot,
                event_id,
                ..
            }) = find_tool_mut(
                projection,
                Some(&tool.tool),
                event
                    .metadata
                    .get("external_call_id")
                    .and_then(|value| value.as_str()),
            ) {
                *slot = status.to_owned();
                *event_id = event.event_id.clone();
            } else {
                projection.transcript.push(TranscriptItem::Tool {
                    name: tool.tool,
                    status: status.to_owned(),
                    event_id: event.event_id.clone(),
                    arguments: None,
                    output: None,
                    call_id: None,
                    attachments: Vec::new(),
                });
            }
            touch_run(projection, event)?;
        }
        KnownPayload::ToolFailed(failed) => {
            if let Some(TranscriptItem::Tool {
                status,
                output,
                event_id,
                ..
            }) = find_tool_mut(projection, Some(&failed.tool), None)
            {
                *status = "failed".to_owned();
                if output.is_none() {
                    *output = Some(failed.error);
                }
                *event_id = event.event_id.clone();
            } else {
                projection.transcript.push(TranscriptItem::Tool {
                    name: failed.tool,
                    status: "failed".to_owned(),
                    event_id: event.event_id.clone(),
                    arguments: None,
                    output: Some(failed.error),
                    call_id: None,
                    attachments: Vec::new(),
                });
            }
            touch_run(projection, event)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
