// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;
use crate::coordinator_helpers::{generate_session_title, wall_clock_exceeded};

pub(super) struct RunStart {
    pub(super) turn_id: TurnId,
    pub(super) wall_started: std::time::Instant,
    pub(super) environment: EnvSnapshot,
}

pub(super) struct RunLifecycleRequest<'a> {
    pub(super) session_id: &'a SessionId,
    pub(super) run_id: &'a RunId,
    pub(super) prompt: &'a str,
    pub(super) references: Option<Value>,
    pub(super) attachments: Vec<blora_content::AttachmentRef>,
    pub(super) cancel: &'a CancelToken,
    pub(super) mode: Mode,
    pub(super) permission_mode: PermissionMode,
    pub(super) model: &'a str,
    pub(super) projection: &'a SessionProjection,
    pub(super) auto_title_enabled: bool,
    pub(super) provider: &'a dyn Provider,
    pub(super) title_prompt: &'a str,
    pub(super) exec_root: &'a str,
}

pub(super) enum ToolFreeTurn {
    Continue,
    Completed(RunId),
}

pub(super) enum RunGate {
    Continue,
    Cancelled(RunId),
    Failed(BloraError),
}

impl Runtime {
    pub(super) fn check_run_gate(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        wall_started: std::time::Instant,
        cancel: &CancelToken,
    ) -> Result<RunGate> {
        if cancel.is_cancelled() {
            return self
                .cancel_run(session_id, run_id, turn_id)
                .map(RunGate::Cancelled);
        }
        if wall_clock_exceeded(wall_started, self.config.max_wall_secs()) {
            self.record_run_failure(session_id, run_id, turn_id, "wall-clock budget exceeded")?;
            return Ok(RunGate::Failed(BloraError::Other(
                "wall-clock budget exceeded".to_owned(),
            )));
        }
        Ok(RunGate::Continue)
    }

    pub(super) fn report_turn_limit_progress(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        providers: &[Box<dyn Provider>],
        provider_index: &mut usize,
        model: &str,
        mut messages: Vec<ChatMessage>,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<()> {
        messages.push(ChatMessage::text("user", TURN_LIMIT_PROMPT));
        let Ok(request) =
            self.completion_request(session_id, model.to_owned(), messages, Vec::new(), options)
        else {
            return Ok(());
        };
        if let Ok((completion, streamed)) = self.call_with_retry(
            session_id,
            run_id,
            turn_id,
            providers,
            provider_index,
            model,
            &request,
            cancel,
        ) {
            self.record_turn_limit_response(session_id, run_id, turn_id, &completion, &streamed)?;
        }
        Ok(())
    }

    pub(super) fn finish_tool_free_turn(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        turn: u32,
        finish_reason: &str,
        max_turns: u32,
        policy: &mut TurnPolicy,
    ) -> Result<ToolFreeTurn> {
        if policy.should_continue_after_length_limit(finish_reason, turn, max_turns) {
            return Ok(ToolFreeTurn::Continue);
        }
        self.complete_run(session_id, run_id, turn_id, turn + 1)
            .map(ToolFreeTurn::Completed)
    }

    pub(super) fn start_run_lifecycle(&self, request: RunLifecycleRequest<'_>) -> Result<RunStart> {
        let RunLifecycleRequest {
            session_id,
            run_id,
            prompt,
            references,
            attachments,
            cancel,
            mode,
            permission_mode,
            model,
            projection,
            auto_title_enabled,
            provider,
            title_prompt,
            exec_root,
        } = request;
        let turn_id = TurnId::generate();
        let wall_started = std::time::Instant::now();
        self.emit(
            session_id,
            Some(run_id),
            Some(&turn_id),
            KnownPayload::RunCreated(RunCreated {
                mode,
                model: Some(model.to_owned()),
                permission_mode: Some(permission_mode.as_str().to_owned()),
            }),
        )?;
        if cancel.is_cancelled() {
            return match self.cancel_run(session_id, run_id, &turn_id) {
                Err(error) => Err(error),
                Ok(_) => unreachable!(),
            };
        }
        self.emit(
            session_id,
            Some(run_id),
            Some(&turn_id),
            KnownPayload::RunStarted(RunStarted {
                model: Some(model.to_owned()),
            }),
        )?;
        self.emit_referenced_input(
            session_id,
            run_id,
            &turn_id,
            prompt.to_owned(),
            references,
            attachments,
        )?;
        self.maybe_generate_run_title(
            session_id,
            projection,
            auto_title_enabled,
            provider,
            model,
            title_prompt,
            cancel,
        )?;
        let environment = EnvSnapshot::capture_with_options(
            exec_root,
            permission_mode.as_str(),
            self.config.context.git_snapshot,
        );
        self.emit(
            session_id,
            Some(run_id),
            Some(&turn_id),
            KnownPayload::ContextSnapshotCreated(ContextSnapshotCreated {
                snapshot_id: exec_root.to_owned(),
            }),
        )?;
        Ok(RunStart {
            turn_id,
            wall_started,
            environment,
        })
    }

    pub(super) fn abort_repeated_tool_batch(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
    ) -> Result<RunId> {
        self.record_run_failure(session_id, run_id, turn_id, turn_policy::DOOM_LOOP_ERROR)?;
        Err(BloraError::Other(turn_policy::DOOM_LOOP_ERROR.to_owned()))
    }

    pub(super) fn maybe_generate_run_title(
        &self,
        session_id: &SessionId,
        projection: &SessionProjection,
        enabled: bool,
        provider: &dyn Provider,
        model: &str,
        prompt: &str,
        cancel: &CancelToken,
    ) -> Result<()> {
        if !enabled || !self.session_needs_title(session_id, projection)? {
            return Ok(());
        }
        let title = generate_session_title(provider, model, prompt, cancel)
            .ok()
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| derive_session_title(prompt));
        if !title.is_empty() {
            self.set_session_title(session_id, title, true)?;
        }
        Ok(())
    }
}
use blora_events::{RunCancelRequested, RunCancelled};

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_imagine(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        prompt: &str,
        backend: &LocalBackend,
        options: &RunOptions,
        cancel: &CancelToken,
        mode: Mode,
        mcp: Option<&crate::mcp::McpManager>,
        plugins: &[crate::plugins::PluginSpec],
        exec_root: &str,
    ) -> Result<RunId> {
        let image = blora_imagine::ImageRequest::from_user_text(prompt);
        let call = ToolCall {
            id: "imagine-direct".to_owned(),
            name: "generate_image".to_owned(),
            arguments: serde_json::json!({
                "prompt": image.prompt,
                "aspect_ratio": image.aspect_ratio,
                "n": image.count,
            })
            .to_string(),
        };
        self.dispatch_tool_with_policy(
            session_id, run_id, turn_id, backend, &call, options, cancel, mode, mcp, plugins,
            exec_root, None, false,
        )?;
        let summary = self
            .show_session(session_id)?
            .transcript
            .into_iter()
            .rev()
            .find_map(|item| match item {
                blora_session::TranscriptItem::Tool { output, .. } => output,
                _ => None,
            })
            .unwrap_or_else(|| "generate_image finished".to_owned());
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                text: summary.clone(),
                ..Default::default()
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::RunCompleted(RunCompleted {
                summary: Some(summary),
            }),
        )?;
        let _ = self.checkpoint(session_id, Some(run_id), Some("imagine completed"));
        Ok(run_id.clone())
    }

    pub(super) fn record_run_failure(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        error: impl Into<String>,
    ) -> Result<()> {
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::RunFailed(RunFailed {
                error: error.into(),
            }),
        )
    }

    pub(super) fn record_turn_limit_response(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        completion: &Completion,
        streamed: &str,
    ) -> Result<()> {
        let text = if completion.text.is_empty() {
            streamed.to_owned()
        } else {
            completion.text.clone()
        };
        if !text.is_empty() && streamed.is_empty() {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::AssistantDelta(AssistantDelta { text: text.clone() }),
            )?;
        }
        if !text.is_empty() {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                    text,
                    ..Default::default()
                }),
            )?;
        }
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::UsageRecorded(UsageRecorded {
                input_tokens: completion.input_tokens,
                output_tokens: completion.output_tokens,
                cached_tokens: completion.cached_tokens,
            }),
        )
    }

    pub(super) fn complete_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        model_turn: u32,
    ) -> Result<RunId> {
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::RunCompleted(RunCompleted {
                summary: Some(format!("completed in {model_turn} model turns")),
            }),
        )?;
        let _ = self.checkpoint(session_id, Some(run_id), Some("run completed"));
        if self.config.features.memory && self.config.context.include_memory {
            let _ = self.distill_memories(session_id);
        }
        hooks::fire_in(
            self.config.hooks_dir().as_deref(),
            hooks::STOP,
            &serde_json::json!({
                "session_id": session_id.to_string(),
                "run_id": run_id.to_string(),
            })
            .to_string(),
        );
        Ok(run_id.clone())
    }

    pub(crate) fn cancel_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
    ) -> Result<RunId> {
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::RunCancelRequested(RunCancelRequested {
                reason: Some("user".to_owned()),
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::RunCancelled(RunCancelled {
                reason: Some("user".to_owned()),
            }),
        )?;
        Err(BloraError::Cancelled)
    }

    pub(super) fn record_model_response(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        completion: &Completion,
        streamed: &str,
    ) -> Result<()> {
        let assistant_text = if completion.text.is_empty() {
            streamed.to_owned()
        } else {
            completion.text.clone()
        };
        if !assistant_text.is_empty() && streamed.is_empty() {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::AssistantDelta(AssistantDelta {
                    text: assistant_text.clone(),
                }),
            )?;
        }
        if !assistant_text.is_empty() {
            self.emit(
                session_id,
                Some(run_id),
                Some(turn_id),
                KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                    text: assistant_text.clone(),
                    ..Default::default()
                }),
            )?;
            let _ = self.relay_subagent_progress(session_id, &assistant_text);
        }
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::UsageRecorded(UsageRecorded {
                input_tokens: completion.input_tokens,
                output_tokens: completion.output_tokens,
                cached_tokens: completion.cached_tokens,
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::ModelResponseCompleted(ModelResponseCompleted {
                finish_reason: Some(completion.finish_reason.clone()),
            }),
        )
    }

    pub fn run_mock(
        &self,
        session_id: &SessionId,
        prompt: &str,
        cancel: &CancelToken,
        options: &MockRunOptions,
    ) -> Result<RunId> {
        if prompt.trim().is_empty() {
            return Err(BloraError::Other("prompt must not be empty".to_owned()));
        }
        let run_id = RunId::generate();
        let turn_id = TurnId::generate();
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunCreated(RunCreated {
                mode: Mode::Code,
                model: Some(options.model.clone()),
                permission_mode: None,
            }),
        )?;
        if cancel.is_cancelled() {
            return self.cancel_run(session_id, &run_id, &turn_id);
        }
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunStarted(RunStarted {
                model: Some(options.model.clone()),
            }),
        )?;
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::UserInput(UserInput {
                text: prompt.to_owned(),
                ..Default::default()
            }),
        )?;
        let mut assembled = String::new();
        for chunk in &options.chunks {
            if cancel.is_cancelled() {
                return self.cancel_run(session_id, &run_id, &turn_id);
            }
            assembled.push_str(chunk);
            self.emit(
                session_id,
                Some(&run_id),
                Some(&turn_id),
                KnownPayload::AssistantDelta(AssistantDelta {
                    text: chunk.clone(),
                }),
            )?;
        }
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::AssistantMessageCompleted(AssistantMessageCompleted {
                text: assembled,
                ..Default::default()
            }),
        )?;
        self.emit(
            session_id,
            Some(&run_id),
            Some(&turn_id),
            KnownPayload::RunCompleted(RunCompleted {
                summary: Some("mock completed".to_owned()),
            }),
        )?;
        Ok(run_id)
    }
}
