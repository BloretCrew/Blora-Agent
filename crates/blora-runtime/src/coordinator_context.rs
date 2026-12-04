// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;

pub(super) fn compile_turn_messages(
    runtime: &Runtime,
    events: &[EventEnvelope],
    exec_root: &str,
    mode: Mode,
    environment: &EnvSnapshot,
    tool_names: &[String],
    attachments: &dyn blora_content::AttachmentResolver,
) -> Result<Vec<ChatMessage>> {
    compile_messages_with_options(
        events,
        exec_root,
        mode.as_str(),
        environment,
        runtime.compile_options(),
        tool_names,
        Some(attachments),
    )
}

pub(super) fn compile_after_compaction(
    events: &[EventEnvelope],
    exec_root: &str,
    mode: Mode,
    environment: &EnvSnapshot,
    tool_names: &[String],
) -> Result<Vec<ChatMessage>> {
    compile_messages_with_tools(events, exec_root, mode.as_str(), environment, tool_names)
}

pub(super) enum CompactionResult {
    NotNeeded(Vec<ChatMessage>),
    Compacted(Vec<ChatMessage>),
    Cancelled,
}

pub(super) fn prepare_turn_messages(
    runtime: &Runtime,
    session_id: &SessionId,
    model: &str,
    provider: &dyn Provider,
    cancel: &CancelToken,
    budget: &super::ContextBudget,
    exec_root: &str,
    mode: Mode,
    environment: &EnvSnapshot,
    tool_names: &[String],
    attachments: &dyn blora_content::AttachmentResolver,
) -> Result<CompactionResult> {
    let mut events = runtime.store.load_events(session_id)?;
    let messages = compile_turn_messages(
        runtime,
        &events,
        exec_root,
        mode,
        environment,
        tool_names,
        attachments,
    )?;
    compact_if_needed(
        runtime,
        session_id,
        model,
        provider,
        cancel,
        budget,
        &mut events,
        messages,
        exec_root,
        mode,
        environment,
        tool_names,
    )
}

pub(super) fn compact_if_needed(
    runtime: &Runtime,
    session_id: &SessionId,
    model: &str,
    provider: &dyn Provider,
    cancel: &CancelToken,
    budget: &super::ContextBudget,
    events: &mut Vec<EventEnvelope>,
    messages: Vec<ChatMessage>,
    exec_root: &str,
    mode: Mode,
    environment: &EnvSnapshot,
    tool_names: &[String],
) -> Result<CompactionResult> {
    if !budget.should_compact(estimate_messages(&messages)) {
        return Ok(CompactionResult::NotNeeded(messages));
    }
    match runtime.compact_with(session_id, Some((provider, model)), cancel, "auto") {
        Ok(_) => {
            *events = runtime.store.load_events(session_id)?;
            compile_after_compaction(events, exec_root, mode, environment, tool_names)
                .map(CompactionResult::Compacted)
        }
        Err(BloraError::Cancelled) => Ok(CompactionResult::Cancelled),
        Err(error) => {
            tracing::warn!("auto-compaction skipped: {error}");
            Ok(CompactionResult::NotNeeded(messages))
        }
    }
}
