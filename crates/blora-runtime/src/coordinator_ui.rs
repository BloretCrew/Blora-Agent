// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! `present_ui`: the agent publishes a generated interface.
//!
//! The document is validated here, before any client sees it. A rejected
//! request returns an error the model can act on, and publishes nothing.

use super::*;

impl Runtime {
    pub(super) fn present_ui_tool(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        call_id: &str,
        arguments: &Value,
    ) -> Result<String> {
        if !self.config.features.intelligent_ui {
            return Err(BloraError::Policy(
                "generated interfaces are disabled for this agent".to_owned(),
            ));
        }
        let component = arguments
            .get("component")
            .ok_or_else(|| BloraError::Other("present_ui needs a component".to_owned()))?;
        let request: UiRequest = serde_json::from_value(component.clone()).map_err(|error| {
            BloraError::Other(format!("present_ui could not read the component: {error}"))
        })?;
        let ui_id = format!("ui_{}", ui_call_key(call_id));
        let document = request
            .validate(&ui_id)
            .map_err(|error| BloraError::Other(error.message))?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::UiPresented(UiPresented {
                document,
                call_id: Some(call_id.to_owned()),
            }),
        )?;
        Ok("interface presented to the user".to_owned())
    }
}

/// A stable, collision-resistant key derived from the tool call id.
fn ui_call_key(call_id: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let safe: String = call_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(24)
        .collect();
    format!("{safe}_{nanos:x}")
}

// ---------------------------------------------------------------------------
// Streaming interface blocks inside assistant prose
// ---------------------------------------------------------------------------

/// Follows an assistant text stream and compiles fenced `blora-ui` blocks as
/// statements complete. Live partials are emitted as `ui.streaming`; the
/// finished, validated program is published as `ui.presented`.
#[derive(Default)]
pub(super) struct UiStreamSniffer {
    text: String,
    blocks: Vec<StreamBlock>,
}

#[derive(Default)]
struct StreamBlock {
    compiler: blora_ui_lang::StreamCompiler,
    failed: bool,
    announced: bool,
}

/// The deterministic document id for a block in a turn.
#[must_use]
pub(super) fn ui_block_id(turn_id: &TurnId, block_index: u32) -> String {
    format!("ui_{turn_id}_b{block_index}")
}

impl UiStreamSniffer {
    pub(super) fn push(&mut self, delta: &str, turn_id: &TurnId) -> Vec<UiStreaming> {
        self.text.push_str(delta);
        let fences = blora_ui_lang::find_fences(&self.text);
        let mut out = Vec::new();
        for (index, fence) in fences.iter().enumerate() {
            let block_index = u32::try_from(index).unwrap_or(u32::MAX);
            while self.blocks.len() <= index {
                self.blocks.push(StreamBlock::default());
            }
            let block = &mut self.blocks[index];
            if block.failed {
                continue;
            }
            let body = blora_ui_lang::fence_body(&self.text, fence);
            let mut body_text = body.to_owned();
            if fence.closed && !body_text.ends_with('\n') {
                body_text.push('\n');
            }
            let already = block.compiler.source().len();
            if body_text.len() <= already {
                continue;
            }
            let update = block.compiler.push(&body_text[already..]);
            if update.error.is_some() {
                block.failed = true;
                continue;
            }
            if !update.statements.is_empty()
                || (!block.announced
                    && !update.source.is_empty()
                    && update.statements.is_empty()
                    && fence.closed)
            {
                block.announced = true;
                out.push(UiStreaming {
                    ui_id: ui_block_id(turn_id, block_index),
                    source: update.source,
                    block_index,
                });
            }
        }
        out
    }
}

impl Runtime {
    /// Feed a streamed text delta through the interface sniffer, when the
    /// feature is enabled.
    pub(super) fn observe_ui_delta(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        sniffer: &mut Option<UiStreamSniffer>,
        delta: &str,
    ) -> Result<()> {
        if !self.config.features.intelligent_ui {
            return Ok(());
        }
        let sniffer = sniffer.get_or_insert_with(UiStreamSniffer::default);
        for streaming in sniffer.push(delta, turn_id) {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::UiStreaming(streaming),
            )?;
        }
        Ok(())
    }

    /// Publish every complete fenced interface block in a finished assistant
    /// message. Invalid blocks are skipped so the raw code fence stays readable.
    pub(super) fn publish_ui_blocks(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        text: &str,
    ) -> Result<()> {
        if !self.config.features.intelligent_ui {
            return Ok(());
        }
        for (index, fence) in blora_ui_lang::find_fences(text).iter().enumerate() {
            if !fence.closed {
                continue;
            }
            let body = blora_ui_lang::fence_body(text, fence);
            if body.trim().is_empty() {
                continue;
            }
            let Ok(program) = blora_ui_lang::parse(body) else {
                continue;
            };
            if blora_ui_lang::validate(body, &program).is_err() {
                continue;
            }
            let Ok(fallback) = blora_ui_lang::fallback_text(&program) else {
                continue;
            };
            let summary: String = fallback
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("interactive interface")
                .chars()
                .take(200)
                .collect();
            let block_index = u32::try_from(index).unwrap_or(u32::MAX);
            let document = UiDocument::from_program(
                ui_block_id(turn_id, block_index),
                summary,
                body,
                fallback,
            );
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::UiPresented(UiPresented {
                    document,
                    call_id: None,
                }),
            )?;
        }
        Ok(())
    }
}
