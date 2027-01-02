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

/// Latest provider-reported input token count after the most recent completed
/// compaction. Usage recorded before a compaction describes the old transcript
/// and must not re-trigger compaction immediately.
fn last_reported_input_tokens(events: &[blora_events::EventEnvelope]) -> Option<u64> {
    for event in events.iter().rev() {
        match event.event_type.as_str() {
            "context.compaction.completed" => return None,
            "usage.recorded" => {
                return event
                    .payload
                    .get("input_tokens")
                    .and_then(serde_json::Value::as_u64);
            }
            _ => {}
        }
    }
    None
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
    // The char-based estimator can undercount CJK text, URLs and tool schemas by 2x
    // or more; also honour the provider-reported prompt size of the latest model
    // call since the last compaction so long-running group sessions still compact.
    let estimated = estimate_messages(&messages);
    let reported = last_reported_input_tokens(events);
    let effective_tokens = estimated.max(reported.unwrap_or(0));
    if !budget.should_compact(effective_tokens) {
        return Ok(CompactionResult::NotNeeded(messages));
    }
    // A configured Compact route runs the summary with its own provider/model; if the route
    // cannot be built, fall back to the main run provider/model.
    let mut routed_options = RunOptions::default();
    runtime.apply_purpose_route(&mut routed_options, crate::ModelPurpose::Compact);
    let routed = match runtime.provider_chain(&routed_options, &routed_options.provider) {
        Ok(chain) => chain
            .into_iter()
            .next()
            .filter(|_| !routed_options.model.trim().is_empty())
            .map(|provider| (provider, routed_options.model.clone())),
        Err(_) => None,
    };
    let (compact_provider, compact_model): (&dyn Provider, &str) = match routed.as_ref() {
        Some((provider, routed_model)) => (provider.as_ref(), routed_model.as_str()),
        None => (provider, model),
    };
    match runtime.compact_with(
        session_id,
        Some((compact_provider, compact_model)),
        cancel,
        "auto",
    ) {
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

    #[test]
    fn reported_input_tokens_after_last_compaction_calibrate_threshold() {
        use blora_events::{
            ContextCompactionCompleted, EventEnvelope, KnownPayload, NewEvent, UsageRecorded,
        };
        let session = SessionId::generate();
        let usage = |sequence: u64, input_tokens: u64| {
            EventEnvelope::stamped(
                NewEvent::new(
                    session.clone(),
                    KnownPayload::UsageRecorded(UsageRecorded {
                        input_tokens,
                        output_tokens: 1,
                        cached_tokens: 0,
                    }),
                ),
                sequence,
            )
            .unwrap()
        };
        let compaction = |sequence: u64| {
            EventEnvelope::stamped(
                NewEvent::new(
                    session.clone(),
                    KnownPayload::ContextCompactionCompleted(ContextCompactionCompleted {
                        summary: "s".to_owned(),
                        preserve_from_sequence: Some(1),
                        tokens_before: 1,
                        tokens_after: 1,
                    }),
                ),
                sequence,
            )
            .unwrap()
        };

        assert_eq!(last_reported_input_tokens(&[]), None);
        assert_eq!(
            last_reported_input_tokens(&[usage(1, 120_000)]),
            Some(120_000)
        );
        // Usage before the latest compaction describes the old transcript and must be ignored.
        assert_eq!(
            last_reported_input_tokens(&[usage(1, 120_000), compaction(2)]),
            None
        );
        // Usage recorded after compaction is the new baseline.
        assert_eq!(
            last_reported_input_tokens(&[usage(1, 120_000), compaction(2), usage(3, 30_000)]),
            Some(30_000)
        );
        // A newer usage after compaction wins over older post-compaction usage.
        assert_eq!(
            last_reported_input_tokens(&[compaction(1), usage(2, 30_000), usage(3, 45_000),]),
            Some(45_000)
        );
    }
}
