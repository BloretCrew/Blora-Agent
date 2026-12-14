// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;
use blora_content::ToolOutcome;

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch_tool_with_policy(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        backend: &LocalBackend,
        call: &ToolCall,
        options: &RunOptions,
        cancel: &CancelToken,
        mode: Mode,
        mcp: Option<&crate::mcp::McpManager>,
        plugins: &[crate::plugins::PluginSpec],
        workspace: &str,
        precomputed: Option<Result<ToolOutcome>>,
        nudge: bool,
    ) -> Result<()> {
        let Some((backend, arguments)) = self.prepare_tool_dispatch(
            session_id, run_id, turn_id, backend, call, options, cancel, mode,
        )?
        else {
            return Ok(());
        };
        let backend = &backend;
        let mut effective = options.clone();
        effective.permission = Some(backend.policy().mode());
        effective.auto_approve = backend.policy().mode().auto_approve();
        let options = &effective;
        let execute = |backend: &LocalBackend| -> Result<ToolOutcome> {
            let result: Result<String> = match call.name.as_str() {
                "web_search" | "web_fetch" => self.execute_web(
                    session_id,
                    backend,
                    options,
                    &call.name,
                    &arguments,
                    cancel,
                    Some((run_id, turn_id)),
                ),
                "shell" => {
                    self.execute_shell(session_id, run_id, turn_id, backend, &arguments, cancel)
                }
                "delegate" => self.delegate_tool(session_id, &arguments, options, cancel),
                "handoff" => self.handoff_tool(session_id, &arguments),
                "structured_output" => {
                    self.structured_output_tool(session_id, run_id, turn_id, &arguments, options)
                }
                "present_ui" => {
                    self.present_ui_tool(session_id, run_id, turn_id, &call.id, &arguments)
                }
                "read_file" | "view_image" | "list_dir" | "search" | "grep" | "glob"
                    if !self.config.context.git_snapshot =>
                {
                    Err(BloraError::Policy(
                        "workspace read tools are disabled for this agent".to_owned(),
                    ))
                }
                "execute_code" => {
                    if !self.config.features.background_processes {
                        return Err(BloraError::Policy(
                            "execute_code is disabled for this agent".to_owned(),
                        ));
                    }
                    self.execute_code_tool(
                        session_id, run_id, turn_id, &arguments, backend, options, cancel,
                    )
                }
                "workflow" => self.workflow_tool(session_id, run_id, turn_id, &arguments, options),
                "goal" => self.goal_tool(session_id, run_id, turn_id, &arguments),
                "team" => self.team_tool(session_id, run_id, turn_id, &arguments, options),
                "team_task" => self.team_task_tool(session_id, run_id, turn_id, &arguments),
                "git_worktree" => {
                    let action = arguments
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("list");
                    if matches!(action, "enter" | "exit") {
                        self.worktree_session(
                            session_id, run_id, turn_id, action, &arguments, backend,
                        )
                    } else {
                        ToolRegistry::execute_outcome_with_services(
                            backend,
                            session_id.as_str(),
                            "git_worktree",
                            &arguments,
                            &self.config.tool_services,
                        )
                        .map(|outcome| outcome.as_text())
                    }
                }
                "subagent" => self
                    .manage_subagent_tool(session_id, run_id, turn_id, &arguments, options, cancel),
                "schedule" => self.schedule_tool(session_id, run_id, turn_id, &arguments, options),
                "schedule_task" => self.schedule_task_tool(session_id, &arguments, options),
                "artifact" => self.artifact_tool(session_id, run_id, turn_id, &arguments, backend),
                "enter_plan_mode" => {
                    self.enter_plan_mode(session_id, run_id, turn_id, &arguments, options)
                }
                "exit_plan_mode" => self.exit_plan_mode(
                    session_id, run_id, turn_id, &arguments, backend, options, cancel,
                ),
                "mcp_list_resources" | "mcp_read_resource" | "mcp_list_prompts"
                | "mcp_get_prompt" => self.mcp_tools(&call.name, &arguments, mcp),
                name if name.starts_with("mcp__") => {
                    backend
                        .policy()
                        .require(backend.policy().mcp_server(name), name)?;
                    mcp.ok_or_else(|| BloraError::Other("MCP client is not connected".to_owned()))
                        .and_then(|client| client.call(name, &arguments))
                }
                name if name.starts_with("plugin__") => {
                    crate::plugins::execute(backend, plugins, name, &arguments)
                }
                "remember" | "recall" | "forget" => {
                    self.memory_tool(&call.name, workspace, &arguments)
                }
                "ask_user" => {
                    let questions = crate::input::normalize_questions(&arguments)?;
                    self.ask_user(
                        session_id,
                        run_id,
                        turn_id,
                        &call.id,
                        questions,
                        options.can_ask || options.interactive,
                        cancel,
                    )
                }
                "skill" => {
                    if !self.config.features.skills || !self.config.context.include_skills {
                        return Err(BloraError::Policy(
                            "skill loading is disabled for this agent".to_owned(),
                        ));
                    }
                    ToolRegistry::execute_outcome_with_services(
                        backend,
                        session_id.as_str(),
                        &call.name,
                        &arguments,
                        &self.config.tool_services,
                    )
                    .map(|outcome| outcome.as_text())
                }
                "skill_manage" => {
                    if !self.config.features.skills || !self.config.context.include_skills {
                        Err(BloraError::Policy(
                            "skill management is disabled for this agent".to_owned(),
                        ))
                    } else {
                        self.manage_skill(
                            session_id,
                            run_id,
                            turn_id,
                            workspace,
                            arguments
                                .get("action")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                            arguments
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                            arguments.get("content").and_then(Value::as_str),
                            arguments
                                .get("scope")
                                .and_then(Value::as_str)
                                .unwrap_or("workspace"),
                        )
                    }
                }
                "session_search" => self.session_search_text(
                    session_id,
                    arguments
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    arguments
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map_or(8, |n| n as usize),
                ),
                "tool_search" => self.tool_search(
                    session_id, run_id, turn_id, &arguments, mode, options, mcp, plugins,
                ),
                "update_plan" => self.update_plan_tool(session_id, run_id, turn_id, &arguments),
                _ => {
                    return ToolRegistry::execute_outcome_with_services(
                        backend,
                        session_id.as_str(),
                        &call.name,
                        &arguments,
                        &self.config.tool_services,
                    );
                }
            };
            result.map(ToolOutcome::text)
        };
        let first = if let Some(host) = self.host_tool(&call.name) {
            let mut allowed = true;
            if host.requires_approval() && options.permission_mode() != PermissionMode::Yolo {
                let summary = format!("{} requires approval", call.name);
                allowed = self.authorize_action(
                    session_id, run_id, turn_id, call, &arguments, &summary, options, backend,
                    cancel,
                )?;
            }
            if allowed {
                let context = KernelToolContext {
                    session_id: session_id.clone(),
                    run_id: run_id.clone(),
                    call_id: call.id.clone(),
                    workspace: Some(std::path::PathBuf::from(workspace)),
                    cancel: cancel.clone(),
                };
                host.call(&context, arguments.clone())
                    .map_err(|error| BloraError::Other(format!("{}: {}", call.name, error.message)))
            } else {
                Err(BloraError::Policy(format!(
                    "{} was denied by the host",
                    call.name
                )))
            }
        } else {
            match precomputed {
                Some(result) => result,
                None => execute(backend),
            }
        };
        let intercepted = match first {
            Err(BloraError::ApprovalRequired(summary))
                if (options.interactive || backend.policy().mode() == PermissionMode::Auto)
                    && !matches!(call.name.as_str(), "web_search" | "web_fetch") =>
            {
                if self.authorize_action(
                    session_id, run_id, turn_id, call, &arguments, &summary, options, backend,
                    cancel,
                )? {
                    let granted = LocalBackend::new(backend.policy().granting(&summary))
                        .with_process_session(session_id)
                        .with_isolation(backend.isolation())
                        .with_pty_enabled(self.config.tool_services.pty_enabled);
                    execute(&granted)
                } else {
                    Err(BloraError::Policy(summary))
                }
            }
            other => other,
        };
        let after = hooks::run_in(
            self.config.hooks_dir().as_deref(),
            hooks::TOOL_AFTER,
            &json!({
                "session_id": session_id.to_string(),
                "tool": call.name,
                "arguments": arguments,
                "ok": intercepted.is_ok(),
                "output": intercepted.as_ref().ok().map(|t| blora_context::head_tail(&t.as_text(), 4_000)),
            }),
        );
        match intercepted {
            Ok(outcome) => self.record_tool_success_output(
                session_id,
                run_id,
                turn_id,
                call,
                workspace,
                outcome,
                after.additional_context,
                nudge,
            ),
            Err(BloraError::ApprovalRequired(summary)) => {
                let message = format!(
                    "approval required for {summary}. Approve interactively or configure the applicable permission before retrying."
                );
                self.record_tool_failure_output(session_id, run_id, turn_id, call, message)?;
                if !options.interactive {
                    Err(BloraError::ApprovalRequired(summary))
                } else {
                    Ok(())
                }
            }
            Err(err) => self.record_tool_failure_output(
                session_id,
                run_id,
                turn_id,
                call,
                format!("tool error: {err}"),
            ),
        }
    }
}
