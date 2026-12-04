// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::DaemonClient;
use super::recovery::{EventFeed, RecoveryState};
use super::requests::apply_lease_renewal_transition;
use super::run_monitor::RunMonitor;
use super::sessions::SessionList;
use super::state::{LeaseRenewal, renew_lease_if_due};
use std::time::Instant;

pub(super) fn tick(
    client: &DaemonClient,
    lease: &mut Option<(String, super::ClientLease, Instant)>,
    event_feed: &mut EventFeed,
    run_monitor: &mut RunMonitor,
    recovery: &mut RecoveryState,
    sessions: &mut SessionList,
    message: &mut String,
    redraw: &mut bool,
    now: Instant,
    width: usize,
) {
    let renewal = renew_lease_if_due(client, lease, now);
    if let Some(renewal) = renewal.as_ref() {
        apply_lease_renewal_transition(
            match renewal {
                LeaseRenewal::Renewed => LeaseRenewal::Renewed,
                LeaseRenewal::Expired(notice) => LeaseRenewal::Expired(notice.clone()),
            },
            event_feed,
            message,
            redraw,
        );
    }

    let feed_update = event_feed.sync(client, message);
    EventFeed::apply_update(feed_update, message, redraw);

    let session_id = lease.as_ref().map(|(session_id, _, _)| session_id.as_str());
    let monitor_update = run_monitor.update(client, recovery, now, session_id, width);
    sessions.apply_monitor_transition(monitor_update, &mut event_feed.lines, message, redraw);
}
