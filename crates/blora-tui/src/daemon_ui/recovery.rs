// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Safety gates and state restoration for interrupted daemon runs.

use super::SessionSnapshot;

pub(super) fn restore_interrupted_request(
    request_id: &str,
    replacement_request_id: Option<&str>,
    recovery_required: &mut bool,
    recovery_confirmed: &mut bool,
    interrupted_request_id: &mut Option<String>,
    confirmed_replacement_id: &mut Option<String>,
    recovery_history_reviewed: &mut bool,
) {
    *recovery_required = true;
    *interrupted_request_id = Some(request_id.to_owned());
    *confirmed_replacement_id = replacement_request_id.map(str::to_owned);
    *recovery_confirmed = confirmed_replacement_id.is_some();
    *recovery_history_reviewed = *recovery_confirmed;
}

pub(super) fn can_submit_run(recovery_required: bool, recovery_confirmed: bool) -> bool {
    !recovery_required || recovery_confirmed
}

pub(super) fn recovery_replacement_request_id(pending: &mut Option<String>) -> &str {
    pending.get_or_insert_with(|| blora_types::SessionId::generate().to_string())
}

pub(super) fn recovery_history_is_reviewable(complete: bool, gap: bool) -> bool {
    complete && !gap
}

pub(super) fn can_acknowledge_recovery_review(
    recovery_required: bool,
    history_reviewed: bool,
    recovery_confirmed: bool,
) -> bool {
    recovery_required && history_reviewed && !recovery_confirmed
}

pub(super) fn restore_snapshot_recovery_state(
    snapshot: &SessionSnapshot,
    recovery_required: &mut bool,
    recovery_confirmed: &mut bool,
    interrupted_request_id: &mut Option<String>,
    confirmed_replacement_id: &mut Option<String>,
    recovery_history_reviewed: &mut bool,
) {
    if snapshot.run_status.as_deref() == Some("interrupted")
        && let Some(request_id) = snapshot.interrupted_request_id.as_deref()
    {
        restore_interrupted_request(
            request_id,
            snapshot.recovery_replacement_request_id.as_deref(),
            recovery_required,
            recovery_confirmed,
            interrupted_request_id,
            confirmed_replacement_id,
            recovery_history_reviewed,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_request_id_is_stable_until_cleared() {
        let mut pending = None;
        let first = recovery_replacement_request_id(&mut pending).to_owned();
        assert_eq!(recovery_replacement_request_id(&mut pending), first);
        pending = None;
        assert_ne!(recovery_replacement_request_id(&mut pending), first);
    }

    #[test]
    fn run_submission_requires_confirmation_after_interruption() {
        assert!(can_submit_run(false, false));
        assert!(!can_submit_run(true, false));
        assert!(can_submit_run(true, true));
    }

    #[test]
    fn history_must_be_complete_and_gap_free_before_review() {
        assert!(recovery_history_is_reviewable(true, false));
        assert!(!recovery_history_is_reviewable(true, true));
        assert!(!recovery_history_is_reviewable(false, false));
    }

    #[test]
    fn review_ack_requires_required_review_and_no_prior_ack() {
        assert!(!can_acknowledge_recovery_review(true, false, false));
        assert!(can_acknowledge_recovery_review(true, true, false));
        assert!(!can_acknowledge_recovery_review(true, true, true));
    }
}
