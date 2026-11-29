// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Bounded canonical event-history pagination for session APIs.

use super::*;

#[derive(Deserialize)]
pub(super) struct EventHistoryQuery {
    #[serde(default)]
    after: u64,
    #[serde(default = "default_event_limit")]
    limit: usize,
}

fn default_event_limit() -> usize {
    500
}

#[derive(Serialize)]
pub(super) struct EventHistoryPage {
    events: Vec<blora_events::EventEnvelope>,
    after: u64,
    next_after: u64,
    has_more: bool,
}

pub(super) async fn session_event_history(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Query(query): Query<EventHistoryQuery>,
) -> Result<Json<EventHistoryPage>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    ensure_session(&state, &headers, &session_id)?;
    let limit = query.limit.clamp(1, MAX_EVENT_HISTORY_PAGE);
    let mut events = state
        .runtime
        .events_after_limit(&session_id, query.after, limit.saturating_add(1))
        .map_err(ApiError::from)?;
    let has_more = events.len() > limit;
    if has_more {
        events.pop();
    }
    let next_after = events.last().map_or(query.after, |event| event.sequence);
    Ok(Json(EventHistoryPage {
        events,
        after: query.after,
        next_after,
        has_more,
    }))
}
