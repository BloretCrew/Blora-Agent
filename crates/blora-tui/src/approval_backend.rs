// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Approval resolution capability shared by local and daemon TUI backends.

pub trait ApprovalBackend {
    fn resolve_approval(&self, approval_id: &str, allow: bool) -> Result<(), String>;
}

impl ApprovalBackend for blora_runtime::Runtime {
    fn resolve_approval(&self, approval_id: &str, allow: bool) -> Result<(), String> {
        let id = blora_types::ApprovalId::parse(approval_id).map_err(|error| error.to_string())?;
        blora_runtime::Runtime::resolve_approval(self, &id, allow)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_runtime::Runtime;
    use blora_storage::SqliteStore;
    use blora_types::ApprovalId;

    #[test]
    fn runtime_approval_backend_resolves_only_the_explicit_approval_id() {
        let runtime = Runtime::new(SqliteStore::open_in_memory().unwrap());
        assert!(ApprovalBackend::resolve_approval(&runtime, "invalid-id", true).is_err());
        let id = ApprovalId::generate();
        assert!(ApprovalBackend::resolve_approval(&runtime, id.as_str(), true).is_err());
    }
}

impl ApprovalBackend for crate::daemon_client::DaemonClient {
    fn resolve_approval(&self, approval_id: &str, allow: bool) -> Result<(), String> {
        crate::daemon_client::DaemonClient::resolve_approval(self, approval_id, allow)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}
