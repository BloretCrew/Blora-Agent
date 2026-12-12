// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session permission overrides and policy-bound execution backends.

use super::*;

impl Runtime {
    pub(super) fn enter_plan_mode(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        options: &RunOptions,
    ) -> Result<String> {
        let current = self.session_permission_mode(session_id, options.permission_mode())?;
        if current == PermissionMode::Plan {
            return Ok("already in plan mode; only .blora/plan.md is writable".to_owned());
        }
        self.store
            .set_session_setting(session_id, "permission.before_plan", current.as_str())?;
        self.store.set_session_setting(
            session_id,
            "permission_mode",
            PermissionMode::Plan.as_str(),
        )?;
        let reason = arguments.get("reason").and_then(Value::as_str);
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PermissionChanged(PermissionChanged {
                from: Some(current.as_str().to_owned()),
                to: PermissionMode::Plan.as_str().to_owned(),
                source: Some("tool".to_owned()),
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PlanModeChanged(PlanModeChanged {
                entered: true,
                reason: reason.map(str::to_owned),
            }),
        )?;
        Ok(format!(
            "plan mode entered. Research only; write the plan to .blora/plan.md, then call exit_plan_mode.{}",
            reason
                .map(|reason| format!(" Reason: {reason}"))
                .unwrap_or_default()
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn exit_plan_mode(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        turn_id: &TurnId,
        arguments: &Value,
        backend: &LocalBackend,
        options: &RunOptions,
        cancel: &CancelToken,
    ) -> Result<String> {
        if self.session_permission_mode(session_id, options.permission_mode())?
            != PermissionMode::Plan
        {
            return Err(BloraError::Other(
                "exit_plan_mode is only available in plan mode".to_owned(),
            ));
        }
        let plan = arguments
            .get("plan")
            .and_then(Value::as_str)
            .filter(|plan| !plan.trim().is_empty())
            .ok_or_else(|| BloraError::Other("exit_plan_mode needs a plan".to_owned()))?;
        let approve = arguments
            .get("approve")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if options.interactive && !approve {
            let summary = "leave plan mode and write .blora/plan.md";
            if !self.await_approval(
                session_id,
                run_id,
                turn_id,
                "exit_plan_mode",
                summary,
                cancel,
            )? {
                return Err(BloraError::Policy("plan not approved".to_owned()));
            }
        } else if !approve {
            return Err(BloraError::Other(
                "non-interactive exit_plan_mode requires approve=true".to_owned(),
            ));
        }
        let plan: String = plan.chars().take(200_000).collect();
        backend.write_file(".blora/plan.md", &plan)?;
        let restore = self
            .store
            .get_session_setting(session_id, "permission.before_plan")?
            .and_then(|value| PermissionMode::parse(&value))
            .unwrap_or(PermissionMode::Ask);
        self.store
            .set_session_setting(session_id, "permission_mode", restore.as_str())?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PermissionChanged(PermissionChanged {
                from: Some(PermissionMode::Plan.as_str().to_owned()),
                to: restore.as_str().to_owned(),
                source: Some("tool".to_owned()),
            }),
        )?;
        self.emit(
            session_id,
            Some(run_id),
            Some(turn_id),
            KnownPayload::PlanModeChanged(PlanModeChanged {
                entered: false,
                reason: None,
            }),
        )?;
        Ok(format!(
            "exited plan mode; restored {}; plan saved to .blora/plan.md",
            restore.as_str()
        ))
    }

    pub(super) fn session_permission_mode(
        &self,
        session_id: &SessionId,
        fallback: PermissionMode,
    ) -> Result<PermissionMode> {
        Ok(self
            .store
            .get_session_setting(session_id, "permission_mode")?
            .and_then(|value| PermissionMode::parse(&value))
            .unwrap_or(fallback))
    }

    pub(super) fn backend_for_permission(
        &self,
        session_id: &SessionId,
        backend: &LocalBackend,
    ) -> Result<LocalBackend> {
        let mode = self.session_permission_mode(session_id, backend.policy().mode())?;
        Ok(LocalBackend::new(
            Policy::with_mode(backend.policy().workspace(), mode)?
                .with_network(self.config.network_allowed()),
        )
        .with_process_session(session_id)
        .with_isolation(backend.isolation()))
    }
}
