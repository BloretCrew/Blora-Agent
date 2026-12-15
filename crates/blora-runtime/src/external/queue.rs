// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_types::{BloraError, CancelToken, Result, RunId, SessionId};

use crate::Runtime;

pub(super) fn drain(
    runtime: &Runtime,
    session_id: &SessionId,
    cancel: &CancelToken,
    mut run: impl FnMut(&str) -> Result<RunId>,
) -> Result<()> {
    while !cancel.is_cancelled() {
        let queued = runtime.store.take_steers(session_id)?;
        if queued.is_empty() {
            break;
        }
        for (index, message) in queued.iter().enumerate() {
            if cancel.is_cancelled() {
                restore(runtime, session_id, &queued[index..])?;
                return Err(BloraError::Cancelled);
            }
            let before = runtime.last_sequence(session_id)?;
            let result = run(message);
            if result.is_err() || cancel.is_cancelled() {
                let recorded = runtime
                    .events(session_id)?
                    .iter()
                    .any(|event| event.sequence > before && event.event_type == "user.input");
                let remaining = if recorded { index + 1 } else { index };
                restore(runtime, session_id, &queued[remaining..])?;
                return match result {
                    Err(error) => Err(error),
                    Ok(_) => Err(BloraError::Cancelled),
                };
            }
        }
    }
    Ok(())
}

fn restore(runtime: &Runtime, session_id: &SessionId, messages: &[String]) -> Result<()> {
    for message in messages {
        runtime.store.queue_steer(session_id, message)?;
    }
    Ok(())
}
