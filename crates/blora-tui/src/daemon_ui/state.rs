use crate::daemon_client::SessionSnapshot;
use serde_json::Value;

pub(super) fn exit_released_lease(result: &Value) -> bool {
    result["exit_cancelled"] == false
}

pub(super) fn session_is_busy(snapshot: &SessionSnapshot) -> bool {
    !matches!(
        snapshot.run_status.as_deref(),
        None | Some("idle" | "succeeded" | "completed" | "failed" | "cancelled" | "interrupted",)
    )
}

pub(super) fn pending_input_fields(input: Option<&Value>) -> Option<(&str, &str)> {
    let input = input?;
    Some((input["request_id"].as_str()?, input["question"].as_str()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(status: Option<&str>) -> SessionSnapshot {
        let mut value = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":0
        });
        if let Some(status) = status {
            value["run_status"] = serde_json::json!(status);
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn pending_input_requires_request_id_and_question() {
        assert!(pending_input_fields(None).is_none());
        assert!(pending_input_fields(Some(&serde_json::json!({"request_id":"ask_1"}))).is_none());
        assert_eq!(
            pending_input_fields(Some(&serde_json::json!({
                "request_id":"ask_1",
                "question":"Ship it?"
            }))),
            Some(("ask_1", "Ship it?"))
        );
    }

    #[test]
    fn lease_switch_requires_explicit_exit_release_confirmation() {
        assert!(exit_released_lease(
            &serde_json::json!({"exit_cancelled":false})
        ));
        assert!(!exit_released_lease(
            &serde_json::json!({"exit_cancelled":true})
        ));
        assert!(!exit_released_lease(&serde_json::json!({})));
        assert!(!exit_released_lease(
            &serde_json::json!({"exit_cancelled":"false"})
        ));
    }

    #[test]
    fn unknown_session_status_is_treated_as_busy() {
        assert!(!session_is_busy(&snapshot(Some("idle"))));
        assert!(session_is_busy(&snapshot(Some("running"))));
        assert!(session_is_busy(&snapshot(Some("waiting_approval"))));
        assert!(!session_is_busy(&snapshot(None)));
        assert!(session_is_busy(&snapshot(Some("future_unknown_status"))));
    }
}
