use crate::{ApiError, AppState};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use blora_types::{SessionId, TeamId, TeamTaskId};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions/{id}/teams", get(session_teams))
        .route("/api/teams/{id}/board", get(team_board))
        .route("/api/teams/{id}/tasks/{task}/move", post(move_team_task))
        .route(
            "/api/teams/{id}/tasks/{task}/cancel",
            post(cancel_team_task),
        )
        .route("/api/teams/{id}/tasks/{task}/retry", post(retry_team_task))
}

#[cfg(test)]
mod tests {
    use crate::tests::{message_test_state, test_runtime};
    use axum::{body::Body, http::Request};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    #[tokio::test]
    async fn team_board_and_task_mutations_reject_a_different_session_owner() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("teams.db");
        let store = blora_storage::SqliteStore::open(&database).unwrap();
        let runtime_store = blora_storage::SqliteStore::open(&database).unwrap();
        let runtime = std::sync::Arc::new(test_runtime(runtime_store));
        let workspace = directory.path().join("shared-workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace_path = workspace.to_string_lossy().into_owned();
        let (owner, owner_token) = runtime.create_user("team workspace user").unwrap();
        let (other, other_token) = runtime.create_user("other workspace user").unwrap();
        let owner_session = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: workspace_path.clone(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime.set_session_user(&owner_session, &owner.id).unwrap();
        let other_session = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: workspace_path.clone(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime.set_session_user(&other_session, &other.id).unwrap();
        let now = chrono::Utc::now();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&blora_storage::TeamRecord {
                owner_session_id: Some(owner_session.clone()),
                id: team.clone(),
                workspace_path: workspace_path.clone(),
                name: "private board".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        assert_eq!(
            store.get_team(&team).unwrap().unwrap().owner_session_id,
            Some(owner_session.clone())
        );
        assert_eq!(
            runtime.get_team(&team).unwrap().unwrap().owner_session_id,
            Some(owner_session.clone())
        );
        let column_id = "ready".to_owned();
        store
            .insert_team_column(&blora_storage::TeamColumnRecord {
                id: column_id.clone(),
                team_id: team.clone(),
                name: "Ready".to_owned(),
                position: 0,
                wip_limit: None,
            })
            .unwrap();
        let task = blora_types::TeamTaskId::generate();
        store
            .insert_team_task(&blora_storage::TeamTaskRecord {
                id: task.clone(),
                team_id: team.clone(),
                column_id: None,
                title: "restricted task".to_owned(),
                description: None,
                status: "failed".to_owned(),
                priority: 1,
                assignee_agent_id: None,
                depends_on_json: None,
                blocked_reason: None,
                review_state: None,
                heartbeat_at: None,
                created_at: now,
                updated_at: now,
                completed_at: None,
                dispatch_agent_id: None,
                attempt: 0,
                max_attempts: 3,
            })
            .unwrap();
        let mut state = message_test_state(runtime, workspace);
        state.require_auth = true;
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {other_token}").parse().unwrap(),
        );
        let router = crate::app(state);
        let owned_board = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/teams/{team}/board"))
                    .header("host", "127.0.0.1")
                    .header("authorization", format!("Bearer {owner_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(owned_board.status(), axum::http::StatusCode::OK);
        let board: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(owned_board.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(board["tasks"][0]["attempt"], 0);
        assert_eq!(board["tasks"][0]["max_attempts"], 3);
        for (method, uri, body) in [
            ("GET", format!("/api/teams/{team}/board"), String::new()),
            (
                "POST",
                format!("/api/teams/{team}/tasks/{task}/move"),
                r#"{"column_id":"ready"}"#.to_owned(),
            ),
            (
                "POST",
                format!("/api/teams/{team}/tasks/{task}/cancel"),
                String::new(),
            ),
            (
                "POST",
                format!("/api/teams/{team}/tasks/{task}/retry"),
                String::new(),
            ),
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(&uri)
                        .header("host", "127.0.0.1")
                        .header("authorization", format!("Bearer {other_token}"))
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                axum::http::StatusCode::FORBIDDEN,
                "{method} {uri}"
            );
        }
        let owner_board = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/teams/{team}/board"))
                    .header("host", "127.0.0.1")
                    .header("authorization", format!("Bearer {owner_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(owner_board.status(), axum::http::StatusCode::OK);
        let owner_move = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/teams/{team}/tasks/{task}/move"))
                    .header("host", "127.0.0.1")
                    .header("authorization", format!("Bearer {owner_token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"column_id": column_id}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(owner_move.status(), axum::http::StatusCode::OK);
        let events = store.load_events(&owner_session).unwrap();
        let task_event = events
            .iter()
            .find(|event| event.event_type == "team.task.updated")
            .unwrap();
        assert_eq!(task_event.payload["task_id"], task.as_str());
        assert_eq!(task_event.payload["action"], "move");
        assert_eq!(store.get_team_task(&task).unwrap().unwrap().status, "ready");
        let response = router
            .oneshot(
                Request::builder()
                    .uri(format!("/api/sessions/{other_session}/teams"))
                    .header("host", "127.0.0.1")
                    .header("authorization", format!("Bearer {other_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_ne!(owner_session, other_session);
    }

    #[tokio::test]
    async fn team_task_cancel_and_retry_api_matches_storage_state_matrix() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("team-task-matrix.db");
        let store = blora_storage::SqliteStore::open(&database).unwrap();
        let runtime_store = blora_storage::SqliteStore::open(&database).unwrap();
        let runtime = std::sync::Arc::new(test_runtime(runtime_store));
        let workspace = directory.path().join("matrix-workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace_path = workspace.to_string_lossy().into_owned();
        let (owner, token) = runtime.create_user("team task matrix owner").unwrap();
        let session = runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: workspace_path.clone(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime.set_session_user(&session, &owner.id).unwrap();
        let now = chrono::Utc::now();
        let team = blora_types::TeamId::generate();
        store
            .insert_team(&blora_storage::TeamRecord {
                owner_session_id: Some(session.clone()),
                id: team.clone(),
                workspace_path,
                name: "task matrix".to_owned(),
                description: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let cases = [
            ("in_progress", 0, 3, "cancel", true, Some("cancelled")),
            ("interrupted", 0, 3, "cancel", true, Some("cancelled")),
            ("interrupted", 0, 3, "retry", true, Some("ready")),
            ("failed", 0, 3, "retry", true, Some("ready")),
            ("cancelled", 0, 3, "retry", true, Some("ready")),
            ("ready", 0, 3, "cancel", true, Some("cancelled")),
            ("done", 0, 3, "cancel", false, None),
            ("done", 0, 3, "retry", false, None),
            ("failed", 3, 3, "retry", false, None),
        ];
        let task_ids = cases
            .iter()
            .map(|(status, attempt, max_attempts, _, _, _)| {
                let id = blora_types::TeamTaskId::generate();
                store
                    .insert_team_task(&blora_storage::TeamTaskRecord {
                        id: id.clone(),
                        team_id: team.clone(),
                        column_id: None,
                        title: format!("{status} task"),
                        description: None,
                        status: (*status).to_owned(),
                        priority: 1,
                        assignee_agent_id: None,
                        depends_on_json: None,
                        blocked_reason: None,
                        review_state: None,
                        heartbeat_at: None,
                        created_at: now,
                        updated_at: now,
                        completed_at: None,
                        dispatch_agent_id: None,
                        attempt: *attempt,
                        max_attempts: *max_attempts,
                    })
                    .unwrap();
                id
            })
            .collect::<Vec<_>>();

        let mut state = message_test_state(runtime, workspace);
        state.require_auth = true;
        let router = crate::app(state);
        for ((status, _, _, action, expected_result, expected_status), task_id) in
            cases.iter().zip(task_ids.iter())
        {
            let result_field = if *action == "cancel" {
                "cancelled"
            } else {
                "queued"
            };
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/teams/{team}/tasks/{task_id}/{action}"))
                        .header("host", "127.0.0.1")
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status_code = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                status_code,
                axum::http::StatusCode::OK,
                "{status} {action}: {}",
                String::from_utf8_lossy(&body)
            );
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body[result_field], *expected_result, "{status} {action}");
            let task = store.get_team_task(task_id).unwrap().unwrap();
            assert_eq!(task.status.as_str(), expected_status.unwrap_or(status));
        }
    }

    #[tokio::test]
    async fn restarted_runtime_recovers_stale_dispatch_and_owner_can_retry() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("restart-recovery.db");
        let workspace = directory.path().join("recovery-workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace_path = workspace.to_string_lossy().into_owned();
        let session;
        let team;
        let task;
        let child;
        {
            let store = blora_storage::SqliteStore::open(&database).unwrap();
            let runtime = test_runtime(blora_storage::SqliteStore::open(&database).unwrap());
            let (owner, _) = runtime.create_user("restart recovery owner").unwrap();
            session = runtime
                .create_session(blora_storage::CreateSession {
                    title: None,
                    workspace_path: workspace_path.clone(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            runtime.set_session_user(&session, &owner.id).unwrap();
            child = runtime
                .create_session(blora_storage::CreateSession {
                    title: None,
                    workspace_path: workspace_path.clone(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: Some(session.clone()),
                })
                .unwrap();
            let agent_id = blora_types::AgentId::generate();
            let created = chrono::Utc::now() - chrono::Duration::minutes(20);
            store
                .insert_agent(&blora_storage::AgentRecord {
                    id: agent_id.clone(),
                    parent_session_id: session.clone(),
                    child_session_id: child.clone(),
                    role: "worker".to_owned(),
                    depth: 1,
                    status: "running".to_owned(),
                    budget_turns: 4,
                    workspace_read_only: false,
                    summary: None,
                    summary_delivered: false,
                    owner_pid: None,
                    cancel_requested: false,
                    created_at: created,
                    updated_at: created,
                })
                .unwrap();
            team = blora_types::TeamId::generate();
            store
                .insert_team(&blora_storage::TeamRecord {
                    owner_session_id: Some(session.clone()),
                    id: team.clone(),
                    workspace_path: workspace_path.clone(),
                    name: "restart recovery".to_owned(),
                    description: None,
                    created_at: created,
                    updated_at: created,
                })
                .unwrap();
            task = blora_types::TeamTaskId::generate();
            store
                .insert_team_task(&blora_storage::TeamTaskRecord {
                    id: task.clone(),
                    team_id: team.clone(),
                    column_id: None,
                    title: "recover interrupted work".to_owned(),
                    description: None,
                    status: "in_progress".to_owned(),
                    priority: 1,
                    assignee_agent_id: Some(agent_id.clone()),
                    dispatch_agent_id: Some(agent_id.clone()),
                    depends_on_json: None,
                    blocked_reason: None,
                    review_state: None,
                    heartbeat_at: None,
                    created_at: created,
                    updated_at: created,
                    completed_at: None,
                    attempt: 1,
                    max_attempts: 3,
                })
                .unwrap();
            drop(runtime);
        }

        let recovery_store = blora_storage::SqliteStore::open(&database).unwrap();
        let restarted_runtime = std::sync::Arc::new(test_runtime(
            blora_storage::SqliteStore::open(&database).unwrap(),
        ));
        // The user token is intentionally not recoverable from its stored
        // hash, so establish a new owner identity after the restart.
        let (owner, owner_token) = restarted_runtime.create_user("recovery operator").unwrap();
        restarted_runtime
            .set_session_user(&session, &owner.id)
            .unwrap();
        restarted_runtime
            .set_session_user(&child, &owner.id)
            .unwrap();
        let recovered = restarted_runtime
            .reconcile_stale_team_dispatches(chrono::Duration::seconds(1))
            .unwrap();
        assert_eq!(recovered.len(), 1);
        assert!(
            restarted_runtime
                .reconcile_stale_team_dispatches(chrono::Duration::seconds(1))
                .unwrap()
                .is_empty()
        );
        let recovery_event = recovery_store
            .load_events(&session)
            .unwrap()
            .into_iter()
            .find(|event| event.event_type == "team.task.updated")
            .unwrap();
        assert_eq!(recovery_event.payload["task_id"], task.to_string());
        assert_eq!(recovery_event.payload["status"], "interrupted");
        assert_eq!(recovery_event.payload["action"], "stale_dispatch_recovered");
        assert_eq!(
            recovery_event.payload["agent_session_id"],
            child.to_string()
        );
        let mut state = crate::tests::message_test_state(restarted_runtime.clone(), workspace);
        state.require_auth = true;
        let router = crate::app(state);
        let board = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/teams/{team}/board"))
                    .header("host", "127.0.0.1")
                    .header("authorization", format!("Bearer {owner_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(board.status(), axum::http::StatusCode::OK);
        let board: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(board.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(board["tasks"][0]["id"], task.to_string());
        assert_eq!(board["tasks"][0]["status"], "interrupted");
        assert_eq!(board["tasks"][0]["attempt"], 1);

        let retry = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/teams/{team}/tasks/{task}/retry"))
                    .header("host", "127.0.0.1")
                    .header("authorization", format!("Bearer {owner_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(retry.status(), axum::http::StatusCode::OK);
        let retried = recovery_store.get_team_task(&task).unwrap().unwrap();
        assert_eq!(retried.status, "ready");
        assert_eq!(retried.attempt, 1);
        assert_eq!(retried.dispatch_agent_id, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_startup_recovers_stale_dispatch_through_listener_path() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("listener-recovery.db");
        let workspace = directory.path().join("listener-recovery-workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace_path = workspace.to_string_lossy().into_owned();
        let session;
        let child;
        let agent_id;
        let team;
        let task;
        let created = chrono::Utc::now() - chrono::Duration::minutes(20);
        {
            let store = blora_storage::SqliteStore::open(&database).unwrap();
            let runtime = test_runtime(blora_storage::SqliteStore::open(&database).unwrap());
            let (owner, _) = runtime.create_user("listener recovery owner").unwrap();
            session = runtime
                .create_session(blora_storage::CreateSession {
                    title: None,
                    workspace_path: workspace_path.clone(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            runtime.set_session_user(&session, &owner.id).unwrap();
            child = runtime
                .create_session(blora_storage::CreateSession {
                    title: None,
                    workspace_path: workspace_path.clone(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: Some(session.clone()),
                })
                .unwrap();
            agent_id = blora_types::AgentId::generate();
            store
                .insert_agent(&blora_storage::AgentRecord {
                    id: agent_id.clone(),
                    parent_session_id: session.clone(),
                    child_session_id: child.clone(),
                    role: "worker".to_owned(),
                    depth: 1,
                    status: "running".to_owned(),
                    budget_turns: 4,
                    workspace_read_only: false,
                    summary: None,
                    summary_delivered: false,
                    owner_pid: None,
                    cancel_requested: false,
                    created_at: created,
                    updated_at: created,
                })
                .unwrap();
            team = blora_types::TeamId::generate();
            store
                .insert_team(&blora_storage::TeamRecord {
                    owner_session_id: Some(session.clone()),
                    id: team.clone(),
                    workspace_path: workspace_path.clone(),
                    name: "listener recovery".to_owned(),
                    description: None,
                    created_at: created,
                    updated_at: created,
                })
                .unwrap();
            task = blora_types::TeamTaskId::generate();
            store
                .insert_team_task(&blora_storage::TeamTaskRecord {
                    id: task.clone(),
                    team_id: team.clone(),
                    column_id: None,
                    title: "recover through listener".to_owned(),
                    description: None,
                    status: "in_progress".to_owned(),
                    priority: 1,
                    assignee_agent_id: Some(agent_id.clone()),
                    dispatch_agent_id: Some(agent_id.clone()),
                    depends_on_json: None,
                    blocked_reason: None,
                    review_state: None,
                    heartbeat_at: None,
                    created_at: created,
                    updated_at: created,
                    completed_at: None,
                    attempt: 1,
                    max_attempts: 3,
                })
                .unwrap();
        }

        let rerun_runtime = Arc::new(test_runtime(
            blora_storage::SqliteStore::open(&database).unwrap(),
        ));
        let (owner, owner_token) = rerun_runtime.create_user("listener operator").unwrap();
        rerun_runtime.set_session_user(&session, &owner.id).unwrap();
        rerun_runtime.set_session_user(&child, &owner.id).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let server_runtime = rerun_runtime.clone();
        let server_workspace = workspace.clone();
        let connector_home = Some(directory.path().join("connector-home"));
        let server = tokio::spawn(async move {
            crate::server_runtime::serve_with_listener_and_control(
                server_runtime,
                listener,
                server_workspace,
                true,
                async move {
                    let _ = shutdown_rx.await;
                },
                None,
                None,
                connector_home,
            )
            .await
        });

        let board_url = format!("http://{address}/api/teams/{team}/board");
        let board_token = owner_token.clone();
        let board_body = tokio::task::spawn_blocking(move || {
            let response = ureq::get(&board_url)
                .set("Authorization", &format!("Bearer {board_token}"))
                .call()
                .unwrap();
            response.into_string().unwrap()
        })
        .await
        .unwrap();
        let board: serde_json::Value = serde_json::from_str(&board_body).unwrap();
        assert_eq!(board["tasks"][0]["id"], task.to_string());
        assert_eq!(board["tasks"][0]["status"], "interrupted");

        let store = blora_storage::SqliteStore::open(&database).unwrap();
        assert_eq!(
            store.get_team_task(&task).unwrap().unwrap().status,
            "interrupted"
        );
        let non_listener_recovered = rerun_runtime
            .reconcile_stale_team_dispatches(chrono::Duration::seconds(1))
            .unwrap();
        assert!(non_listener_recovered.is_empty());
        let recovery_events = store
            .load_events(&session)
            .unwrap()
            .into_iter()
            .filter(|event| {
                event.event_type == "team.task.updated"
                    && event.payload["action"] == "worker_finished"
                    && event.payload["status"] == "interrupted"
                    && event.payload["task_id"] == serde_json::json!(task.as_str())
            })
            .count();
        assert_eq!(recovery_events, 1);
        assert_eq!(store.get_agent(&agent_id).unwrap().status, "interrupted");
        assert_eq!(
            store
                .get_team_task(&task)
                .unwrap()
                .unwrap()
                .dispatch_agent_id,
            None
        );
        assert_eq!(
            store
                .get_team_task(&task)
                .unwrap()
                .unwrap()
                .assignee_agent_id,
            Some(agent_id.clone())
        );

        let retry_url = format!("http://{address}/api/teams/{team}/tasks/{task}/retry");
        let retry_body = tokio::task::spawn_blocking(move || {
            let response = ureq::post(&retry_url)
                .set("Authorization", &format!("Bearer {owner_token}"))
                .call()
                .unwrap();
            response.into_string().unwrap()
        })
        .await
        .unwrap();
        let retry: serde_json::Value = serde_json::from_str(&retry_body).unwrap();
        assert_eq!(retry["queued"], true);
        assert_eq!(store.get_team_task(&task).unwrap().unwrap().status, "ready");

        let _ = shutdown_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn parallel_workers_recover_crashed_task_without_touching_review_task() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("parallel-recovery.db");
        let workspace = directory.path().join("parallel-recovery-workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace_path = workspace.to_string_lossy().into_owned();
        let session;
        let team;
        let completed_child;
        let crashed_child;
        let completed_agent;
        let crashed_agent;
        let review_task;
        let crashed_task;
        {
            let store = blora_storage::SqliteStore::open(&database).unwrap();
            let runtime = test_runtime(blora_storage::SqliteStore::open(&database).unwrap());
            let (owner, _) = runtime.create_user("parallel recovery owner").unwrap();
            session = runtime
                .create_session(blora_storage::CreateSession {
                    title: None,
                    workspace_path: workspace_path.clone(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: None,
                })
                .unwrap();
            runtime.set_session_user(&session, &owner.id).unwrap();
            completed_child = runtime
                .create_session(blora_storage::CreateSession {
                    title: None,
                    workspace_path: workspace_path.clone(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: Some(session.clone()),
                })
                .unwrap();
            crashed_child = runtime
                .create_session(blora_storage::CreateSession {
                    title: None,
                    workspace_path: workspace_path.clone(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: Some(session.clone()),
                })
                .unwrap();
            let now = chrono::Utc::now();
            let stale = now - chrono::Duration::minutes(20);
            completed_agent = blora_types::AgentId::generate();
            crashed_agent = blora_types::AgentId::generate();
            store
                .insert_agent(&blora_storage::AgentRecord {
                    id: completed_agent.clone(),
                    parent_session_id: session.clone(),
                    child_session_id: completed_child.clone(),
                    role: "worker".to_owned(),
                    depth: 1,
                    status: "completed".to_owned(),
                    budget_turns: 4,
                    workspace_read_only: false,
                    summary: Some("finished normally".to_owned()),
                    summary_delivered: true,
                    owner_pid: None,
                    cancel_requested: false,
                    created_at: stale,
                    updated_at: now,
                })
                .unwrap();
            store
                .insert_agent(&blora_storage::AgentRecord {
                    id: crashed_agent.clone(),
                    parent_session_id: session.clone(),
                    child_session_id: crashed_child.clone(),
                    role: "worker".to_owned(),
                    depth: 1,
                    status: "running".to_owned(),
                    budget_turns: 4,
                    workspace_read_only: false,
                    summary: None,
                    summary_delivered: false,
                    owner_pid: None,
                    cancel_requested: false,
                    created_at: stale,
                    updated_at: stale,
                })
                .unwrap();
            team = blora_types::TeamId::generate();
            store
                .insert_team(&blora_storage::TeamRecord {
                    owner_session_id: Some(session.clone()),
                    id: team.clone(),
                    workspace_path: workspace_path.clone(),
                    name: "parallel recovery".to_owned(),
                    description: None,
                    created_at: stale,
                    updated_at: stale,
                })
                .unwrap();
            review_task = blora_types::TeamTaskId::generate();
            store
                .insert_team_task(&blora_storage::TeamTaskRecord {
                    id: review_task.clone(),
                    team_id: team.clone(),
                    column_id: None,
                    title: "completed worker".to_owned(),
                    description: None,
                    status: "review".to_owned(),
                    priority: 2,
                    assignee_agent_id: Some(completed_agent.clone()),
                    dispatch_agent_id: Some(completed_agent.clone()),
                    depends_on_json: None,
                    blocked_reason: None,
                    review_state: None,
                    heartbeat_at: None,
                    created_at: stale,
                    updated_at: now,
                    completed_at: None,
                    attempt: 1,
                    max_attempts: 3,
                })
                .unwrap();
            crashed_task = blora_types::TeamTaskId::generate();
            store
                .insert_team_task(&blora_storage::TeamTaskRecord {
                    id: crashed_task.clone(),
                    team_id: team.clone(),
                    column_id: None,
                    title: "crashed worker".to_owned(),
                    description: None,
                    status: "in_progress".to_owned(),
                    priority: 1,
                    assignee_agent_id: Some(crashed_agent.clone()),
                    dispatch_agent_id: Some(crashed_agent.clone()),
                    depends_on_json: None,
                    blocked_reason: None,
                    review_state: None,
                    heartbeat_at: None,
                    created_at: stale,
                    updated_at: stale,
                    completed_at: None,
                    attempt: 1,
                    max_attempts: 3,
                })
                .unwrap();
        }

        let rerun_runtime = Arc::new(test_runtime(
            blora_storage::SqliteStore::open(&database).unwrap(),
        ));
        let (owner, owner_token) = rerun_runtime.create_user("parallel operator").unwrap();
        let (_, other_token) = rerun_runtime.create_user("parallel outsider").unwrap();
        rerun_runtime.set_session_user(&session, &owner.id).unwrap();
        rerun_runtime
            .set_session_user(&completed_child, &owner.id)
            .unwrap();
        rerun_runtime
            .set_session_user(&crashed_child, &owner.id)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let server_runtime = rerun_runtime.clone();
        let server_workspace = workspace.clone();
        let connector_home = Some(directory.path().join("connector-home"));
        let server = tokio::spawn(async move {
            crate::server_runtime::serve_with_listener_and_control(
                server_runtime,
                listener,
                server_workspace,
                true,
                async move {
                    let _ = shutdown_rx.await;
                },
                None,
                None,
                connector_home,
            )
            .await
        });

        let request = |method: &'static str, path: String, token: String| async move {
            tokio::task::spawn_blocking(move || {
                let url = format!("http://{address}{path}");
                let mut request = if method == "GET" {
                    ureq::get(&url)
                } else {
                    ureq::post(&url)
                };
                request = request.set("Authorization", &format!("Bearer {token}"));
                let response = match request.call() {
                    Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                    Err(error) => panic!("{error}"),
                };
                (response.status(), response.into_string().unwrap())
            })
            .await
            .unwrap()
        };

        let (status, board_body) = request(
            "GET",
            format!("/api/teams/{team}/board"),
            owner_token.clone(),
        )
        .await;
        assert_eq!(status, 200);
        let board: serde_json::Value = serde_json::from_str(&board_body).unwrap();
        let tasks = board["tasks"].as_array().unwrap();
        let review = tasks
            .iter()
            .find(|task| task["id"] == review_task.to_string())
            .unwrap();
        let crashed = tasks
            .iter()
            .find(|task| task["id"] == crashed_task.to_string())
            .unwrap();
        assert_eq!(review["status"], "review");
        assert_eq!(crashed["status"], "interrupted");

        let (status, roster_body) = request(
            "GET",
            format!("/api/sessions/{session}/agents"),
            owner_token.clone(),
        )
        .await;
        assert_eq!(status, 200);
        let roster: serde_json::Value = serde_json::from_str(&roster_body).unwrap();
        let agents = roster["agents"].as_array().unwrap();
        let completed = agents
            .iter()
            .find(|agent| agent["agent_id"] == completed_agent.to_string())
            .unwrap();
        let crashed_roster = agents
            .iter()
            .find(|agent| agent["agent_id"] == crashed_agent.to_string())
            .unwrap();
        assert_eq!(completed["status"], "completed");
        assert_eq!(completed["team_dispatches"][0]["status"], "review");
        assert_eq!(crashed_roster["status"], "interrupted");
        assert_eq!(
            crashed_roster["team_dispatches"][0]["status"],
            "interrupted"
        );

        let (status, _) = request(
            "GET",
            format!("/api/teams/{team}/board"),
            other_token.clone(),
        )
        .await;
        assert_eq!(status, 403);
        let (status, _) = request(
            "POST",
            format!("/api/teams/{team}/tasks/{crashed_task}/retry"),
            other_token,
        )
        .await;
        assert_eq!(status, 403);

        let (status, retry_body) = request(
            "POST",
            format!("/api/teams/{team}/tasks/{crashed_task}/retry"),
            owner_token.clone(),
        )
        .await;
        assert_eq!(status, 200);
        let retry: serde_json::Value = serde_json::from_str(&retry_body).unwrap();
        assert_eq!(retry["queued"], true);

        let store = blora_storage::SqliteStore::open(&database).unwrap();
        let crashed = store.get_team_task(&crashed_task).unwrap().unwrap();
        assert_eq!(crashed.status, "ready");
        assert_eq!(crashed.attempt, 1);
        assert_eq!(crashed.dispatch_agent_id, None);
        let review = store.get_team_task(&review_task).unwrap().unwrap();
        assert_eq!(review.status, "review");
        assert_eq!(review.dispatch_agent_id, Some(completed_agent.clone()));
        assert_eq!(
            store.get_agent(&completed_agent).unwrap().status,
            "completed"
        );
        assert_eq!(
            store.get_agent(&crashed_agent).unwrap().status,
            "interrupted"
        );
        assert_eq!(rerun_runtime.reconcile_stale_agents().unwrap(), 0);
        assert!(
            rerun_runtime
                .reconcile_stale_team_dispatches(chrono::Duration::seconds(300))
                .unwrap()
                .is_empty()
        );
        let recovery_events = store
            .load_events(&session)
            .unwrap()
            .into_iter()
            .filter(|event| {
                event.event_type == "team.task.updated"
                    && event.payload["task_id"] == serde_json::json!(crashed_task.as_str())
                    && event.payload["action"] == "worker_finished"
                    && event.payload["status"] == "interrupted"
            })
            .count();
        assert_eq!(recovery_events, 1);

        let _ = shutdown_tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

async fn cancel_team_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team, task)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let team_id = TeamId::parse(&team).map_err(ApiError::from)?;
    ensure_team_access(&state, &headers, &team_id)?;
    let task_id = TeamTaskId::parse(&task).map_err(ApiError::from)?;
    let updated = state
        .runtime
        .cancel_team_task(&team_id, &task_id)
        .map_err(ApiError::from)?;
    Ok(Json(json!({"task_id": task_id, "cancelled": updated})))
}

async fn retry_team_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team, task)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let team_id = TeamId::parse(&team).map_err(ApiError::from)?;
    ensure_team_access(&state, &headers, &team_id)?;
    let task_id = TeamTaskId::parse(&task).map_err(ApiError::from)?;
    let updated = state
        .runtime
        .retry_team_task(&team_id, &task_id)
        .map_err(ApiError::from)?;
    Ok(Json(json!({"task_id": task_id, "queued": updated})))
}

async fn session_teams(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let session_id = SessionId::parse(&id).map_err(ApiError::from)?;
    crate::ensure_session(&state, &headers, &session_id)?;
    let workspace = state
        .runtime
        .show_session(&session_id)
        .map_err(ApiError::from)?
        .session
        .ok_or_else(|| ApiError("session missing".to_owned()))?
        .workspace_path;
    let caller = crate::current_user(&state, &headers)?;
    let teams = state
        .runtime
        .list_teams(&workspace)
        .map_err(ApiError::from)?
        .into_iter()
        .filter(|team| match team.owner_session_id.as_ref() {
            Some(owner_session) => owner_session == &session_id,
            None => caller.is_none(),
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "teams": teams.iter().map(|team| json!({
            "id": team.id,
            "name": team.name,
            "description": team.description,
        })).collect::<Vec<_>>()
    })))
}

async fn team_board(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let team_id = TeamId::parse(&id).map_err(ApiError::from)?;
    ensure_team_access(&state, &headers, &team_id)?;
    let (columns, tasks) = state.runtime.team_board(&team_id).map_err(ApiError::from)?;
    Ok(Json(json!({
        "columns": columns.iter().map(|column| json!({
            "id": column.id,
            "name": column.name,
            "position": column.position,
            "wip_limit": column.wip_limit,
        })).collect::<Vec<_>>(),
        "tasks": tasks.iter().map(|task| json!({
            "id": task.id,
            "column_id": task.column_id,
            "title": task.title,
            "status": task.status,
            "priority": task.priority,
            "assignee": task.assignee_agent_id,
            "attempt": task.attempt,
            "max_attempts": task.max_attempts,
        })).collect::<Vec<_>>()
    })))
}

#[derive(Deserialize)]
struct MoveTeamTaskRequest {
    column_id: String,
}

async fn move_team_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, task)): Path<(String, String)>,
    Json(body): Json<MoveTeamTaskRequest>,
) -> Result<Json<Value>, ApiError> {
    let team_id = TeamId::parse(&id).map_err(ApiError::from)?;
    ensure_team_access(&state, &headers, &team_id)?;
    let task_id = TeamTaskId::parse(&task).map_err(ApiError::from)?;
    let task = state
        .runtime
        .move_team_task(&team_id, &task_id, &body.column_id)
        .map_err(ApiError::from)?;
    Ok(Json(json!({
        "task": {
            "id": task.id,
            "column_id": task.column_id,
            "title": task.title,
            "status": task.status,
            "priority": task.priority,
        }
    })))
}

fn ensure_team_access(
    state: &AppState,
    headers: &HeaderMap,
    team_id: &TeamId,
) -> Result<(), ApiError> {
    let team = state
        .runtime
        .get_team(team_id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError("team not found".to_owned()))?;
    let caller = crate::current_user(state, headers)?;
    if state.require_auth && caller.is_none() {
        return Err(ApiError::unauthorized());
    }
    if let Some(owner_session_id) = team.owner_session_id.as_ref() {
        crate::ensure_session(state, headers, owner_session_id)?;
        let caller = caller.as_ref().ok_or_else(ApiError::forbidden)?;
        if state
            .runtime
            .session_user_id(owner_session_id)
            .map_err(ApiError::from)?
            .as_deref()
            != Some(caller.id.as_str())
        {
            return Err(ApiError::forbidden());
        }
        return Ok(());
    }
    if caller.is_some() {
        return Err(ApiError::forbidden());
    }
    let sessions = state
        .runtime
        .list_sessions_for_user(None)
        .map_err(ApiError::from)?;
    let mut session = None;
    for candidate in sessions {
        let workspace_matches = candidate.parent_session_id.is_none()
            && std::path::Path::new(&candidate.workspace_path)
                .canonicalize()
                .unwrap_or_else(|_| std::path::Path::new(&candidate.workspace_path).to_path_buf())
                == std::path::Path::new(&team.workspace_path)
                    .canonicalize()
                    .unwrap_or_else(|_| std::path::Path::new(&team.workspace_path).to_path_buf());
        if workspace_matches {
            session = Some(candidate.id);
            break;
        }
    }
    let session = session.ok_or_else(ApiError::forbidden)?;
    crate::ensure_session(state, headers, &session)
}
