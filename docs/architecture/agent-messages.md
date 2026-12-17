<!-- SPDX-License-Identifier: GPL-3.0-or-later -->

# Agent messages

Blora Agent agents can send durable, point-to-point messages to linked agents in the same workspace. The sender is inferred from its session by the runtime. Ordinary unicast is limited to parent-child messages and messages between sibling subagents under the same parent. Team messages are explicit team sends or team broadcasts, and a team leader session can broadcast to active dispatches. Messages are persisted in the session inbox table with a separate `agent_message` mode and excluded from user inbox controls.

## Message body and delivery

The `agent_message` tool supports these actions:

- `send` (default): requires `target_agent_id`, `message`, and a string `message_id`; supports `kind`, `correlation_id`, and `delivery`.
- `read`: requires `target_agent_id` (it must equal the caller Agent ID) and `message_id`; only delivered messages can be marked read.
- `respond` / `fail`: requires `message_id`, `response_key`, and respectively `message` or `reason`.

`message_id` for `read`, `respond`, and `fail` accepts a positive integer or a decimal integer string so the persisted inbox ID can be echoed by models as JSON numbers or strings. Empty, non-decimal, zero, negative, and overflowing values are rejected.

The HTTP send body is `{message, message_id, sender_session_id?, kind?, correlation_id?, delivery?}`. Missing `sender_session_id` defaults to the target's parent session. `message_id` is a caller-provided idempotency key scoped by sender, target, and key: it is required, trimmed non-empty, and at most 256 bytes. Retrying the same key with the same content and routing fields returns the existing message. A retry conflicts when the stored message differs in text, kind, correlation ID, wake flag, team, or sender agent. `message` is trimmed non-empty and limited to 20,000 characters. `correlation_id`, when provided, must be 1..256 bytes and non-whitespace.

`kind` defaults to `text`; the runtime accepts any non-empty kind of 1..64 bytes with no control characters. Known kinds are `text`, `task`, `task_result`, `approval_request`, `approval_response`, `shutdown_request`, `shutdown_response`, and `status`. Unknown kinds remain stored and are ignored by consumers that do not understand them.

`delivery` is `queue` or `wake` and defaults to `queue`. `queue` accepts only running targets. `wake` interrupts a running target's current sampling turn, establishes a resume/wakeup for completed or failed targets, and rejects cancelled, interrupted, or archived targets. Other terminal or archived target states also reject queue delivery. At the next turn boundary the runtime appends a canonical `user.input` event with sender context and marks the message delivered in one transaction. The inbox item's status is the canonical delivery state: `pending`, `delivered`, `read`, `responded`, `rejected`, or `failed`.

## Authorization

Runtime sends require Blora harness, the same workspace, a sender that is running and has not requested cancellation, and a target that has not requested cancellation. An agent cannot message itself.

Ordinary unicast authorization accepts only parent-child sessions and same-parent sibling agents. Shared active team membership does not make an ordinary unicast implicitly team-scoped. Team messages are created by an explicit team send or by team broadcast and carry `message_team_id`.

The full visibility relationship precedence is parent-child, shared active team, then same-parent sibling. This precedence determines message visibility and read authorization, while ordinary unicast sending uses the narrower parent-child and same-parent sibling rule.

Team links are valid only while both participants have an active dispatch in that team (`in_progress` or `review`). A team-tagged message is visible and readable only while the recipient dispatch and the sender dispatch or owner leader relationship remain active. When either side's dispatch ends, visibility, reads, and responses for that team-tagged message are revoked. An independent same-parent sibling message remains visible and readable after its members' team dispatches end.

The HTTP caller must be authorized for the target agent's parent session and for any explicitly supplied `sender_session_id`. `read`, `respond`, and `fail` must be performed by the receiving Agent. A team message sent by another Agent requires both participants' team dispatches to remain active when the response is accepted.

## Listing, pagination, and receipts

`GET /api/agents/{id}/messages` accepts `status`, `after`, `limit`, and optional `sender_session_id`. `limit` defaults to 50 and is clamped to 1..100. The response is `{agent_id, messages, next_after, has_more}`. Visibility is limited to sender sessions accessible through the caller: parent-child sessions, same-parent sibling sessions, messages exchanged while a shared team dispatch was active, and owner leader messages for teams where the target has an active dispatch and the owner session is accessible to the caller. An owner session can differ from the target's parent session and is still included when the caller can access it. `sender_session_id` is applied before pagination. An accessible sender outside the visible scope returns an empty page, while an inaccessible sender returns 403.

`POST /api/agents/{id}/messages/{message_id}/read` marks a delivered message read and returns `{agent_id, message_id, read:bool}`. Repeating it is idempotent and does not append another event. The endpoint is intended for the recipient Agent. A team-tagged message whose recipient or sender dispatch has ended, or whose owner leader relationship has ended, returns `read:false` and is not updated.

`POST /api/agents/{id}/messages/{message_id}/respond` accepts `{response_key, message?, reason?}` and returns `{agent_id, message_id, recorded:bool}`. Exactly one of `message` or `reason` must be supplied. `response_key` is required (1..256 bytes). Responses are supported only for messages with a non-empty `correlation_id`, kind `task`, `approval_request`, or `shutdown_request`, and an agent sender. Reusing the same key with the same content is idempotent. Different text, failure reason, kind, or correlation conflicts. The response inbox message, requester-session queued event, response event, and request terminal status commit in one SQLite transaction.

Owner leader broadcasts have `sender_agent_id=None`. They support persistence, listing visibility, delivery, and read projections while the target dispatch is active. Correlated responses require an agent sender and are not supported for owner leader messages. Agent-to-agent correlated request-response remains supported.

## Broadcast and team messages

`POST /api/teams/{id}/messages` accepts `{sender_session_id, message, message_id, kind?, correlation_id?, delivery?}`. Only the team's owner session can act as leader. It must be in the same workspace, use the Blora harness, and not be a child agent session. The runtime targets only agents with active dispatches (`in_progress` or `review`) in that team. The response is `{team_id, recipients:[{agent_id, accepted, message_id?, status?, error?}]}`. Rejected recipients include only `agent_id`, `accepted`, and `error`; accepted recipients include `message_id` and `status`.

Each accepted recipient message is team-tagged with `message_team_id=Some(team_id)`, `sender_agent_id=None`, and `sender_session_id=Some(owner_session)`. The runtime derives a deterministic client key from the sender session, caller key, and recipient Agent ID. A retry with matching sender, text, kind, correlation ID, team, and delivery returns the existing message without another queued event. A retry with different fields returns a per-recipient `agent message idempotency key conflict` error. Each per-recipient key must be 1..=256 bytes, otherwise that recipient receives `accepted:false` with a key-length error while other recipients can still succeed.

## Events and activity projection

Agent messages use a versioned event payload (`schema_version`, `kind`, optional `correlation_id`). Older events replay with version 1 and kind `text`, and unrecognized event types remain replayable. Structured request/response correlation is carried by `correlation_id`.

The owner-scoped `GET /api/sessions/{session_id}/agent-activity` endpoint exposes a read-only projection of user-visible harness lifecycle events across that session and its Agent descendants. Only events with `Visibility::User` and one of these types are included:

`subagent.spawned`, `subagent.resumed`, `subagent.resume_failed`, `agent.follow_up_task_created`, `agent.follow_up_task_completed`, `agent.message.queued`, `agent.message.delivered`, `agent.message.read`, `agent.message.rejected`, `agent.message.responded`, `agent.message.failed`, `subagent.completed`, `subagent.failed`, and `team.task.updated`.

The response is `{session_id, items:[{session_id, sequence, timestamp, type, summary, actor}], next_after:{session_id, sequence, timestamp}|null, has_more}`. Items are ordered by `(timestamp, session_id, sequence)`. A cursor must supply all three of `after_session_id`, `after_sequence`, and `after_timestamp`; partial cursors return 400. The cursor must point to an identifiable user-visible event in that session with a matching millisecond timestamp; otherwise the request returns 400. The default limit is 50 and the runtime clamps it to 1..100. Unknown or non-displayable events are skipped and event payloads or message bodies are never exposed.

Follow-up task creation and terminal status use distinct canonical events. Terminal status is recorded by `agent.follow_up_task_completed` in the same transaction as task projection changes and Agent/team terminal events.

## Response timeout projection

Response deadlines are a query-time projection, not persisted rows or canonical events. A non-empty `correlation_id` on a message of kind `task`, `approval_request`, or `shutdown_request` produces a five-minute deadline from message creation. `response_overdue` is true only when the message status is `pending`, `delivered`, or `read` and the current time has passed that deadline. Later terminal statuses leave the deadline visible as information while no longer reporting overdue.
