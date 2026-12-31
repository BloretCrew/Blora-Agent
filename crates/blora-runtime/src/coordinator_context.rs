// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;

pub(super) fn session_compile_options(runtime: &Runtime, session_id: &SessionId) -> CompileOptions {
    let mut options = runtime.compile_options();
    if let Ok(Some(im_block)) = runtime.im_session_prompt_block(session_id) {
        // IM sessions must not inherit host-machine project rules or workspace
        // `.blora/memory.md`; only their isolated member memories and trust rules.
        options.include_rules = false;
        options.include_memory = false;
        options.extra_context = Some(match options.extra_context.take() {
            Some(existing) if !existing.trim().is_empty() => format!("{existing}\n\n{im_block}"),
            _ => im_block,
        });
    }
    options
}

pub(super) fn compile_turn_messages(
    runtime: &Runtime,
    session_id: &SessionId,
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
        session_compile_options(runtime, session_id),
        tool_names,
        Some(attachments),
    )
}

pub(super) fn compile_after_compaction(
    runtime: &Runtime,
    session_id: &SessionId,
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
        session_compile_options(runtime, session_id),
        tool_names,
        Some(attachments),
    )
}

pub(super) enum CompactionResult {
    NotNeeded(Vec<ChatMessage>),
    Compacted(Vec<ChatMessage>),
    Cancelled,
}

pub(super) struct TurnMessageContext<'a> {
    pub(super) runtime: &'a Runtime,
    pub(super) session_id: &'a SessionId,
    pub(super) model: &'a str,
    pub(super) provider: &'a dyn Provider,
    pub(super) cancel: &'a CancelToken,
    pub(super) budget: &'a super::ContextBudget,
    pub(super) exec_root: &'a str,
    pub(super) mode: Mode,
    pub(super) environment: &'a EnvSnapshot,
    pub(super) tool_names: &'a [String],
    pub(super) attachments: &'a dyn blora_content::AttachmentResolver,
}

pub(super) fn prepare_turn_messages(context: TurnMessageContext<'_>) -> Result<CompactionResult> {
    let TurnMessageContext {
        runtime,
        session_id,
        model,
        provider,
        cancel,
        budget,
        exec_root,
        mode,
        environment,
        tool_names,
        attachments,
    } = context;
    let mut events = runtime.store.load_events(session_id)?;
    let messages = compile_turn_messages(
        runtime,
        session_id,
        &events,
        exec_root,
        mode,
        environment,
        tool_names,
        attachments,
    )?;
    compact_if_needed(
        TurnMessageContext {
            runtime,
            session_id,
            model,
            provider,
            cancel,
            budget,
            exec_root,
            mode,
            environment,
            tool_names,
            attachments,
        },
        &mut events,
        messages,
    )
}

pub(super) fn compact_if_needed(
    context: TurnMessageContext<'_>,
    events: &mut Vec<EventEnvelope>,
    messages: Vec<ChatMessage>,
) -> Result<CompactionResult> {
    let TurnMessageContext {
        runtime,
        session_id,
        model,
        provider,
        cancel,
        budget,
        exec_root,
        mode,
        environment,
        tool_names,
        attachments,
    } = context;
    if !budget.should_compact(estimate_messages(&messages)) {
        return Ok(CompactionResult::NotNeeded(messages));
    }
    match runtime.compact_with(session_id, Some((provider, model)), cancel, "auto") {
        Ok(_) => {
            *events = runtime.store.load_events(session_id)?;
            compile_after_compaction(
                runtime,
                session_id,
                events,
                exec_root,
                mode,
                environment,
                tool_names,
                attachments,
            )
            .map(CompactionResult::Compacted)
        }
        Err(BloraError::Cancelled) => Ok(CompactionResult::Cancelled),
        Err(error) => {
            tracing::warn!("auto-compaction skipped: {error}");
            Ok(CompactionResult::NotNeeded(messages))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn im_session_compile_options_drop_host_rules_and_memory() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().to_string_lossy().to_string();
        std::fs::write(dir.path().join("CLAUDE.md"), "HOST_RULE_MARKER").unwrap();
        std::fs::create_dir_all(dir.path().join(".blora")).unwrap();
        std::fs::write(dir.path().join(".blora/memory.md"), "HOST_MEMORY_MARKER").unwrap();
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let sid = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: ws.clone(),
                mode: Mode::Agent,
                parent_session_id: None,
            })
            .unwrap();
        runtime.remember(&ws, "k", "HOST_MEMORY_MARKER").unwrap();
        runtime.write_memory_file(&ws).unwrap();

        let before = session_compile_options(&runtime, &sid);
        assert!(before.include_rules && before.include_memory);

        let before_extra = before.extra_context.unwrap_or_default();
        assert!(!before_extra.contains("养猫"));

        let ctx = serde_json::json!({
            "platform": "qq", "chat_type": "group",
            "user_id": "U1", "user_name": "张三",
            "dm_authorized": false, "is_owner": false
        })
        .to_string();
        runtime
            .set_session_im_context(&sid, "im:qq:U1", &ctx)
            .unwrap();
        runtime
            .memory_tool(
                &sid,
                "remember",
                &ws,
                &serde_json::json!({"key":"pet","value":"养猫"}),
            )
            .unwrap();
        let after = session_compile_options(&runtime, &sid);
        assert!(!after.include_rules);
        assert!(!after.include_memory);
        let extra = after.extra_context.unwrap_or_default();
        assert!(extra.contains("养猫"), "{extra}");
        assert!(!extra.contains("HOST_MEMORY_MARKER"), "{extra}");
    }
}
