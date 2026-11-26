// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Backend contract for the Context Usage activity view.

use blora_storage::UsageActivity;

pub trait UsageActivityBackend {
    fn usage_activity(&self, limit: usize) -> Result<UsageActivity, String>;
}

impl UsageActivityBackend for blora_runtime::Runtime {
    fn usage_activity(&self, limit: usize) -> Result<UsageActivity, String> {
        let activity =
            blora_runtime::Runtime::usage_activity(self).map_err(|error| error.to_string())?;
        if activity.samples.len() > limit || activity.sessions.len() > limit {
            return Err(format!(
                "local usage activity exceeds the requested {limit} row limit"
            ));
        }
        Ok(activity)
    }
}

impl UsageActivityBackend for crate::daemon_client::DaemonClient {
    fn usage_activity(&self, limit: usize) -> Result<UsageActivity, String> {
        crate::daemon_client::DaemonClient::usage_activity(self, limit)
            .map(|activity| UsageActivity {
                samples: activity.samples,
                sessions: activity.sessions,
            })
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_storage::SqliteStore;

    #[test]
    fn runtime_usage_backend_preserves_complete_empty_activity() {
        let runtime = blora_runtime::Runtime::new(SqliteStore::open_in_memory().unwrap());
        let activity = UsageActivityBackend::usage_activity(&runtime, 1).unwrap();
        assert!(activity.samples.is_empty());
        assert!(activity.sessions.is_empty());
    }

    #[test]
    fn runtime_usage_backend_allows_empty_activity_at_zero_limit() {
        let runtime = blora_runtime::Runtime::new(SqliteStore::open_in_memory().unwrap());
        let activity = UsageActivityBackend::usage_activity(&runtime, 0).unwrap();
        assert!(activity.samples.is_empty());
        assert!(activity.sessions.is_empty());
    }
}
