// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Generated-interface transcript projection.
//!
//! A published document is identified by `ui_id`. Re-delivering the same
//! document, or a newer revision of it, replaces the earlier entry instead of
//! adding a second one, so a client that reconnects mid-run does not show the
//! same interface twice.

use super::{EventEnvelope, KnownPayload, SessionProjection, TranscriptItem};
use blora_types::Result;

pub(super) fn apply_ui_event(
    projection: &mut SessionProjection,
    event: &EventEnvelope,
    payload: KnownPayload,
) -> Result<bool> {
    if let KnownPayload::UiStreaming(streaming) = &payload {
        return Ok(apply_streaming(projection, event, streaming));
    }

    let KnownPayload::UiPresented(presented) = payload else {
        return Ok(false);
    };
    let document = presented.document;
    let ui_id = document.ui_id.clone();
    if let Some(existing) = projection
        .transcript
        .iter_mut()
        .find(|item| matches!(item, TranscriptItem::Ui { document, .. } if document.ui_id == ui_id))
    {
        let TranscriptItem::Ui {
            document: current, ..
        } = existing
        else {
            unreachable!("filtered by the match above");
        };
        if current.revision > document.revision {
            // A newer revision is already on screen; an older one must not
            // replace it.
            return Ok(true);
        }
        *current = document;
        if let TranscriptItem::Ui { streaming, .. } = existing {
            *streaming = false;
        }
        return Ok(true);
    }
    projection.transcript.push(TranscriptItem::Ui {
        document,
        event_id: event.event_id.clone(),
        streaming: false,
    });
    Ok(true)
}

fn apply_streaming(
    projection: &mut SessionProjection,
    event: &EventEnvelope,
    streaming: &blora_events::UiStreaming,
) -> bool {
    let document = blora_ui_protocol::UiDocument {
        ui_id: streaming.ui_id.clone(),
        version: blora_ui_protocol::UiDocument::from_program("", "", "", "").version,
        revision: 0,
        summary: String::new(),
        components: Vec::new(),
        program: Some(blora_ui_protocol::UiProgram {
            lang_version: 1,
            source: streaming.source.clone(),
            fallback_text: String::new(),
        }),
    };
    if let Some(existing) = projection.transcript.iter_mut().find(|item| {
        matches!(item, TranscriptItem::Ui { document, .. } if document.ui_id == streaming.ui_id)
    }) {
        if let TranscriptItem::Ui {
            document: current,
            streaming: is_streaming,
            ..
        } = existing
            && *is_streaming
            && current.revision == 0
        {
            *current = document;
        }
        return true;
    }
    projection.transcript.push(TranscriptItem::Ui {
        document,
        event_id: event.event_id.clone(),
        streaming: true,
    });
    true
}
