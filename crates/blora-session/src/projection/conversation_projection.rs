// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! User, assistant, reasoning, and input-request transcript projection.

use super::*;
use crate::projection::run_projection::{set_run_status, touch_run};
use crate::projection::transcript_projection::visible_user_input;

pub(super) fn apply_conversation_event(
    projection: &mut SessionProjection,
    event: &EventEnvelope,
    payload: KnownPayload,
) -> Result<bool> {
    match payload {
        KnownPayload::UserInput(input) => {
            let text = visible_user_input(&input.text).to_owned();
            let origin = user_input_origin(event, &text);
            projection.transcript.push(TranscriptItem::User {
                text,
                attachments: input.attachments,
                event_id: event.event_id.clone(),
                origin,
            });
            touch_run(projection, event)?;
        }
        KnownPayload::AssistantDelta(delta) => {
            projection.open_assistant.push_str(&delta.text);
            touch_run(projection, event)?;
        }
        KnownPayload::AssistantMessageCompleted(completed) => {
            let text = if completed.text.is_empty() {
                std::mem::take(&mut projection.open_assistant)
            } else {
                projection.open_assistant.clear();
                completed.text
            };
            projection.transcript.push(TranscriptItem::Assistant {
                text,
                event_id: event.event_id.clone(),
            });
            touch_run(projection, event)?;
        }
        KnownPayload::AssistantReasoning(reasoning) => {
            if let Some(TranscriptItem::Reasoning { text, .. }) = projection.transcript.last_mut() {
                text.push_str(&reasoning.text);
            } else {
                projection.transcript.push(TranscriptItem::Reasoning {
                    text: reasoning.text,
                    event_id: event.event_id.clone(),
                });
            }
            if event.run_id.is_some() {
                touch_run(projection, event)?;
            }
        }
        KnownPayload::InputRequested(request) => {
            let questions = if request.questions.is_empty() {
                vec![AskedQuestion::from_legacy(
                    &request.question,
                    &request.options,
                )]
            } else {
                request.questions.clone()
            };
            projection.pending_input = Some(PendingInput {
                request_id: request.request_id.clone(),
                question: request.question.clone(),
                options: request.options.clone(),
                questions: questions.clone(),
                run_id: event.run_id.clone(),
            });
            projection.transcript.push(TranscriptItem::Question {
                request_id: request.request_id,
                question: request.question,
                options: request.options,
                questions,
                answer: None,
                status: "pending".to_owned(),
                event_id: event.event_id.clone(),
            });
            set_run_status(projection, event, RunStatus::WaitingInput)?;
        }
        KnownPayload::InputProvided(provided) => {
            if projection
                .pending_input
                .as_ref()
                .is_some_and(|pending| pending.request_id == provided.request_id)
            {
                projection.pending_input = None;
            }
            for item in projection.transcript.iter_mut().rev() {
                if let TranscriptItem::Question {
                    request_id,
                    answer,
                    status,
                    ..
                } = item
                    && *request_id == provided.request_id
                {
                    status.clone_from(&if provided.answer.is_some() {
                        "answered".to_owned()
                    } else {
                        "dismissed".to_owned()
                    });
                    answer.clone_from(&provided.answer);
                    break;
                }
            }
            set_run_status(projection, event, RunStatus::Running)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Classify a `user.input` event. The runtime records subagent briefs,
/// subagent results, and inter-agent messages as user input, but only a real
/// prompt typed by the user should be rendered as a user message. Prefer the
/// structured metadata; fall back to the stable text prefixes so events
/// written by older runtimes still render correctly.
fn user_input_origin(event: &EventEnvelope, text: &str) -> UserInputOrigin {
    if event.metadata.contains_key("agent_message_source")
        || event.metadata.contains_key("agent_message_id")
    {
        return UserInputOrigin::AgentMessage;
    }
    if let Some(source) = event.metadata.get("subagent_source") {
        match source.get("kind").and_then(serde_json::Value::as_str) {
            Some("brief") => return UserInputOrigin::SubagentBrief,
            Some("result") => return UserInputOrigin::SubagentResult,
            _ => {}
        }
    }
    if event
        .metadata
        .get("subagent_brief")
        .is_some_and(|value| !value.is_null())
    {
        return UserInputOrigin::SubagentBrief;
    }
    if event
        .metadata
        .get("subagent_result")
        .is_some_and(|value| !value.is_null())
    {
        return UserInputOrigin::SubagentResult;
    }
    UserInputOrigin::from_text(text)
}
