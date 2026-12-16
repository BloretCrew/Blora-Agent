<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Agent messages

Blora Agent agents can send durable, point-to-point messages to linked agents in the same workspace. The sender is inferred from its session by the runtime. A parent can message its child, sibling subagents under the same parent can message one another, and agents connected by an active team dispatch can message each other. Messages are persisted in the session inbox table with a separate `agent_message` mode and excluded from user inbox controls.

## Message body and delivery

The `agent_message` tool supports these actions:

- `send` (default): requires `target_agent_id`, `message`, and a string `message_id`; supports `kind`, `correlation_id`, and `delivery`.
- `read`: requires `target_agent_id` (it must equal the caller Agent ID) and `message_id`; only delivered messages can be marked read.
- `respond` / `fail`: requires `message_id`, `response_key`, and respectively `message` or `reason`.

`message_id` for `read`, `respond`, and `fail` accepts a positive integer or a decimal integer string so the persisted inbox ID can be echoed by models as JSON numbers or strings. Empty, non-decimal, zero, negative, and overflowing values are rejected.

The HTTP send body is `{message, message_id, sender_session_id?, kind?, correlation_id?, delivery?}`. Missing `sender_session_id` defaults to the target's parent session. `message_id` is a caller-provided idempotency key scoped by sender, target, and key: it is required, trimmed non-empty, and at most 256 bytes. Retrying the same key with the same content returns the existing message; different content for that key is a conflict. `message` is trimmed non-empty and limited to 20,000 characters. `correlation_id`, when provided, must be 1..256 bytes and non-whitespace.

`kind` defaults to `text`; the runtime accepts any non-empty kind of 1..64 bytes with no control characters. Known kinds are `text`, `task`, `task_result`, `approval_request`, `approval_response`, `shutdown_request`, `shutdown_response`, and `status`. Unknown kinds remain stored and are ignored by consumers that do not understand them.

`delivery` is `queue` or `wake` and defaults to `queue`. `queue` accepts only running targets. `wake` interrupts a running target's current sampling turn, establishes a resume/wakeup for completed or failed targets, and rejects cancelled, interrupted, or archived targets. Other terminal or archived target states also reject queue delivery. At the next turn boundary the runtime appends a canonical `user.input` event with sender context and marks the message delivered in one transaction. The inbox item's status is the canonical delivery state: `pending`, `delivered`, `read`, `responded`, `rejected`, or `failed`.

## Authorization

Runtime sends require Blora harness, the same workspace, a sender that is running and has not requested cancellation, and a target that has not requested cancellation. An agent cannot message itself. Relationship precedence is parent-child, shared active team, then same-parent sibling.

Team links are valid only while both participants have an active dispatch in that team (`in_progress` or `review`). Editing an assignee does not establish a link. When a team dispatch ends, team-scoped visibility and permission for new reads/responds is revoked, while an independent same-parent sibling relationship remains valid.

The HTTP caller must be authorized for the target agent's parent session and for any explicitly supplied `sender_session_id`. `read`, `respond`, and `fail` must be performed by the receiving Agent. A team message requires both participants' team dispatches to remain active when the response is accepted.

## Listing, pagination, and receipts

`GET /api/agents/{id}/messages` accepts `status`, `after`, `limit`, and optional `sender_session_id`. `limit` defaults to 50 and is clamped to 1..100. The response is `{agent_id, messages, next_after, has_more}`. Visibility is limited to sender sessions accessible through the owner: parent/child sessions, same-parent sibling sessions, and messages exchanged while the shared team dispatch was active. `sender_session_id` is applied before pagination and must itself be accessible.

`POST /api/agents/{id}/messages/{message_id}/read` marks a delivered message read and returns `{agent_id, message_id, read:bool}`. Repeating it is idempotent and does not append another event. The endpoint is intended for the recipient Agent; a team-tagged message whose dispatch has ended is rejected.

`POST /api/agents/{id}/messages/{message_id}/respond` accepts `{response_key, message?, reason?}` and returns `{agent_id, message_id, recorded:bool}`. Exactly one of `message` or `reason` must be supplied. `response_key` is required (1..256 bytes). Responses are supported only for messages with a non-empty `correlation_id` and kind `task`, `approval_request`, or `shutdown_request`. Reusing the same key with the same content is idempotent; different text or failure reason conflicts. The response inbox message, requester-session queued event, response event, and request terminal status commit in one SQLite transaction.

## Broadcast and team messages

`POST /api/teams/{id}/messages` accepts `{sender_session_id, message, message_id, kind?, correlation_id?, delivery?}`. Only the team's owner session can act as leader; it must be in the same workspace, use the Blora harness, and not be a child agent session. The runtime targets only agents with active dispatches (`in_progress` or `review`) in that team. The response is `{team_id, recipients:[{agent_id, accepted, message_id?, status?, error?}]}`. Rejected recipients include only `agent_id`, `accepted`, and `error`; accepted recipients include `message_id` and `status`. Repeated broadcasts reuse per-recipient delivery keys.

## Events and activity projection

Agent messages use a versioned event payload (`schema_version`, `kind`, optional `correlation_id`). Older events replay with version 1 and kind `text`, and unrecognized event types remain replayable. Structured request/response correlation is carried by `correlation_id`.

The owner-scoped `GET /api/sessions/{session_id}/agent-activity` endpoint exposes a read-only projection of user-visible harness lifecycle events across that session and its Agent descendants. Only events with `Visibility::User` and one of these types are included:

`subagent.spawned`, `subagent.resumed`, `subagent.resume_failed`, `agent.follow_up_task_created`, `agent.follow_up_task_completed`, `agent.message.queued`, `agent.message.delivered`, `agent.message.read`, `agent.message.rejected`, `agent.message.responded`, `agent.message.failed`, `subagent.completed`, `subagent.failed`, and `team.task.updated`.

The response is `{session_id, items:[{session_id, sequence, timestamp, type, summary, actor}], next_after:{session_id, sequence, timestamp}|null, has_more}`. Items are ordered by `(timestamp, session_id, sequence)`. A cursor must supply all three of `after_session_id`, `after_sequence`, and `after_timestamp`; partial cursors return 400. The cursor must point to an identifiable user-visible event in that session with a matching millisecond timestamp; otherwise the request returns 400. The default limit is 50 and the runtime clamps it to 1..100. Unknown or non-displayable events are skipped and event payloads or message bodies are never exposed.

Follow-up task creation and terminal status use distinct canonical events. Terminal status is recorded by `agent.follow_up_task_completed` in the same transaction as task projection changes and Agent/team terminal events.

## Response timeout projection

Response deadlines are a query-time projection, not persisted rows or canonical events. A non-empty `correlation_id` on a message of kind `task`, `approval_request`, or `shutdown_request` produces a five-minute deadline from message creation. `response_overdue` is true only when the message status is `pending`, `delivered`, or `read` and the current time has passed that deadline. Later terminal statuses leave the deadline visible as information while no longer reporting overdue.
