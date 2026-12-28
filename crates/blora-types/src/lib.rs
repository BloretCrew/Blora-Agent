// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared identifiers, enumerations, and errors for Blora Agent.

mod actor;
mod cancel;
pub mod channels;
pub mod daemon_network;
mod error;
pub mod group_timeline;
mod harness;
mod id;
pub mod im_sender;
mod mode;
mod private_fs;
mod status;
mod time;
pub mod update;
mod visibility;

pub use actor::Actor;
pub use cancel::CancelToken;
pub use error::{BloraError, Result};
pub use harness::HarnessKind;
pub use id::{
    AgentId, ApprovalId, ArtifactId, CheckpointId, EventId, GoalId, ProcessId, RunId, SessionId,
    TaskId, TeamId, TeamTaskId, TurnId, WorkflowId, WorkflowRunId, WorkspaceId,
};
pub use mode::Mode;
pub use private_fs::{powershell_51_module_path, restrict_private_path};
pub use status::{RunStatus, SessionStatus, TaskStatus};
pub use time::{Clock, FrozenClock, SystemClock};
pub use visibility::Visibility;

/// Canonical event schema version written by this release.
pub const SCHEMA_VERSION: u32 = 1;
