// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

#[test]
fn model_library_tree_reads_numeric_ids_and_provider_summary_fields() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        let body = r#"{"teams":[{"team_id":7,"team_name":"Personal","team_description":"mine","is_personal":true,"is_default":true,"providers":[{"provider_id":9,"provider_name":"Anthropic","provider_notes":"managed","provider_enabled":true,"is_hidden":false,"model_count":12,"visible_model_count":10,"tags":[]}]}],"starred_models":[]}"#;
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
    });
    let connection = Connection::new(&format!("http://{address}"), "sk-fixture").unwrap();
    let library = Client::new(connection).model_library_tree().unwrap();
    server.join().unwrap();
    assert_eq!(library.teams[0].id, "7");
    assert_eq!(library.teams[0].providers[0].id, "9");
    assert_eq!(library.teams[0].providers[0].model_count, 12);
    assert_eq!(library.teams[0].providers[0].visible_model_count, 10);
    assert!(library.teams[0].is_default);
    assert!(!library.teams[0].providers[0].models_loaded);
}

#[test]
fn provider_model_page_uses_real_pagination_contract_and_prices() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = request.as_str();
        assert!(
            head.contains(
                "GET /api/user/team/7/provider/9/models?page=2&limit=50&search= HTTP/1.1"
            )
        );
        let body = r#"{"models":[{"model_id":"claude-4","name":"Claude 4","alias":"opus","provider_id":"9","provider_name":"Anthropic","team_id":7,"team_name":"Personal","input_price_per_1k_tokens":0.015,"output_price_per_1k_tokens":0.075,"test_ok":true,"test_latency_ms":420,"test_tokens_per_second":73.2}],"pagination":{"page":2,"limit":50,"total":51,"has_next":true}}"#;
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
    });
    let connection = Connection::new(&format!("http://{address}"), "sk-fixture").unwrap();
    let page = Client::new(connection)
        .provider_models_page("7", "9", 2, 50, "")
        .unwrap();
    server.join().unwrap();
    assert!(page.has_more);
    assert_eq!(page.models[0].team_id, "7");
    assert_eq!(page.models[0].input_price, Some(0.015));
    assert_eq!(page.models[0].output_price, Some(0.075));
    assert_eq!(page.models[0].test_tokens_per_second, Some(73.2));
}

#[test]
fn search_models_reads_documented_page_and_preserves_user_scope_fields() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = request.as_str();
        assert!(head.contains(
            "GET /api/user/model-library/search?q=claude%20sonnet&page=2&limit=50&include_hidden=1 HTTP/1.1"
        ));
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer sk-fixture")
        );
        let body = r#"{"models":[{"model_id":"anthropic/claude-sonnet-4","name":"Sonnet 4","provider_name":"Anthropic","team_name":"Personal","is_hidden":true}],"pagination":{"page":2,"limit":50,"total":51,"has_next":false}}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
    });
    let connection = Connection::new(&format!("http://{address}"), "sk-fixture").unwrap();
    let page = Client::new(connection)
        .search_models_page("claude sonnet", 2, 50)
        .unwrap();
    server.join().unwrap();
    assert_eq!(page.page, 2);
    assert!(!page.has_more);
    assert_eq!(page.models[0].model_id, "anthropic/claude-sonnet-4");
    assert!(page.models[0].is_hidden);
    assert_eq!(page.models[0].team_name, "Personal");
}

#[test]
fn device_authorize_sends_origin_and_referer_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let expected_origin = format!("origin: {base}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = request.to_ascii_lowercase();
        assert!(head.contains(&expected_origin), "{head}");
        assert!(head.contains("referer: http://"), "{head}");
        let body = r#"{"device_code":"dev_1","user_code":"ABCD-1234","verification_uri":"http://example/verify","verification_uri_complete":"http://example/verify?code=ABCD-1234","expires_in":600,"interval":5}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });
    let code = request_device_code(&base).unwrap();
    server.join().unwrap();
    assert_eq!(code.device_code, "dev_1");
    assert_eq!(code.user_code, "ABCD-1234");
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buffer.extend_from_slice(&chunk[..n]);
                if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buffer.len() >= end + 4 + length {
                        break;
                    }
                } else if buffer.len() > 64 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn reply_json(stream: &mut std::net::TcpStream, status: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .unwrap();
}

#[test]
fn device_code_uses_new_endpoint_and_full_scope() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(request.starts_with("POST /oauth/device/code "), "{request}");
        assert!(
            request.contains(
                "scope=gateway%3Ainvoke%20console%3Aread%20keys%3Amanage%20connector%3Amanage"
            ),
            "{request}"
        );
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"device_code":"dev_2","user_code":"WXYZ-0000","verification_uri":"http://example/verify","verification_uri_complete":"http://example/verify?code=WXYZ-0000","expires_in":600,"interval":5}"#,
        );
    });
    let code = request_device_code(&base).unwrap();
    server.join().unwrap();
    assert_eq!(code.device_code, "dev_2");
}

#[test]
fn device_code_falls_back_to_legacy_endpoint_on_404() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(request.starts_with("POST /oauth/device/code "), "{request}");
        reply_json(&mut stream, "404 Not Found", r#"{"error":"not_found"}"#);
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(
            request.starts_with("POST /oauth/device/authorize "),
            "{request}"
        );
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"device_code":"dev_3","user_code":"LEGACY","verification_uri":"http://example/verify","verification_uri_complete":"http://example/verify?code=LEGACY","expires_in":600,"interval":5}"#,
        );
    });
    let code = request_device_code(&base).unwrap();
    server.join().unwrap();
    assert_eq!(code.device_code, "dev_3");
}

#[test]
fn device_token_parses_api_key_id_and_scope() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"access_token":"crh_access","refresh_token":"crh_refresh","token_type":"Bearer","expires_in":900,"scope":"gateway:invoke console:read keys:manage connector:manage","api_key_id":42}"#,
        );
    });
    let device = DeviceCode {
        device_code: "dev".into(),
        user_code: "code".into(),
        verification_uri: String::new(),
        verification_uri_complete: String::new(),
        expires_in: 60,
        interval: 1,
    };
    let DevicePoll::Authorized(credential) = poll_device_code(&base, &device).unwrap() else {
        panic!("expected authorized");
    };
    server.join().unwrap();
    assert_eq!(credential.access_token, "crh_access");
    assert_eq!(credential.refresh_token.as_deref(), Some("crh_refresh"));
    assert_eq!(credential.api_key_id.as_deref(), Some("42"));
    assert_eq!(credential.scope, DEFAULT_SCOPE);
    assert!(credential.expires_at.is_some());
}

#[test]
fn refresh_oauth_posts_refresh_grant_and_rotates_tokens() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(request.starts_with("POST /oauth/token "), "{request}");
        assert!(request.contains("grant_type=refresh_token"), "{request}");
        assert!(request.contains("refresh_token=old-refresh"), "{request}");
        assert!(request.contains("client_id=blora-agent"), "{request}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"access_token":"new-access","refresh_token":"new-refresh","token_type":"Bearer","expires_in":900,"scope":"gateway:invoke console:read keys:manage connector:manage","api_key_id":"7"}"#,
        );
    });
    let credential = OAuthCredential {
        client_id: "blora-agent".into(),
        access_token: "old-access".into(),
        refresh_token: Some("old-refresh".into()),
        expires_at: Some(0),
        scope: DEFAULT_SCOPE.into(),
        api_key_id: Some("7".into()),
    };
    let refreshed = refresh_oauth(&base, &credential).unwrap();
    server.join().unwrap();
    assert_eq!(refreshed.access_token, "new-access");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("new-refresh"));
    assert_eq!(refreshed.api_key_id.as_deref(), Some("7"));
    assert!(refreshed.expires_at.unwrap() > 0);
}

#[test]
fn model_library_recovers_from_401_by_forcing_token_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("crewrouter.json");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let first = read_request(&mut stream).to_ascii_lowercase();
        assert!(first.starts_with("get /api/user/model-library "), "{first}");
        reply_json(
            &mut stream,
            "401 Unauthorized",
            r#"{"error":"invalid_token","code":"invalid_token"}"#,
        );

        let (mut stream, _) = listener.accept().unwrap();
        let refresh = read_request(&mut stream);
        assert!(refresh.starts_with("POST /oauth/token "), "{refresh}");
        assert!(refresh.contains("grant_type=refresh_token"), "{refresh}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"access_token":"fresh-access","refresh_token":"fresh-refresh","token_type":"Bearer","expires_in":900,"scope":"gateway:invoke","api_key_id":"7"}"#,
        );

        let (mut stream, _) = listener.accept().unwrap();
        let retry = read_request(&mut stream).to_ascii_lowercase();
        assert!(retry.starts_with("get /api/user/model-library "), "{retry}");
        let expected = format!("authorization: {} {}", "bearer", "fresh-access");
        assert!(retry.contains(&expected), "{retry}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"teams":[{"team_id":7,"team_name":"Personal","team_description":"mine","is_personal":true,"is_default":true,"providers":[]}],"starred_models":[]}"#,
        );
    });
    // Token is far from local expiry and disk matches memory, so only a forced
    // refresh on 401 recovers the request.
    let connection = Connection {
        base_url: base,
        api_key: String::new(),
        key_id: None,
        oauth: Some(OAuthCredential {
            client_id: "blora-agent".to_owned(),
            access_token: "old-access".to_owned(),
            refresh_token: Some("old-refresh".to_owned()),
            expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            scope: DEFAULT_SCOPE.to_owned(),
            api_key_id: None,
        }),
        account_username: None,
    };
    crate::save_connection_at(&config_path, &connection).unwrap();
    let library = Client::with_config_path(connection, &config_path)
        .model_library_tree()
        .unwrap();
    server.join().unwrap();
    assert_eq!(library.teams[0].id, "7");
}

#[test]
fn model_library_refreshes_expired_oauth_before_authenticated_request() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("crewrouter.json");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        // The catalog request must first refresh the expired access token.
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(request.starts_with("POST /oauth/token "), "{request}");
        assert!(request.contains("grant_type=refresh_token"), "{request}");
        assert!(request.contains("refresh_token=old-refresh"), "{request}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"access_token":"new-access","refresh_token":"new-refresh","token_type":"Bearer","expires_in":900,"scope":"gateway:invoke console:read keys:manage connector:manage","api_key_id":"7"}"#,
        );

        // Only then may the management request go out, with the new token.
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = request.to_ascii_lowercase();
        assert!(
            head.starts_with("get /api/user/model-library "),
            "{request}"
        );
        assert!(
            head.contains("authorization: bearer new-access"),
            "{request}"
        );
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"teams":[{"team_id":7,"team_name":"Personal","team_description":"mine","is_personal":true,"is_default":true,"providers":[]}],"starred_models":[]}"#,
        );
    });
    let connection = Connection {
        base_url: base.clone(),
        api_key: String::new(),
        key_id: None,
        oauth: Some(OAuthCredential {
            client_id: "blora-agent".to_owned(),
            access_token: "old-access".to_owned(),
            refresh_token: Some("old-refresh".to_owned()),
            expires_at: Some(0),
            scope: DEFAULT_SCOPE.to_owned(),
            api_key_id: None,
        }),
        account_username: None,
    };
    let library = Client::with_config_path(connection, &config_path)
        .model_library_tree()
        .unwrap();
    server.join().unwrap();
    assert_eq!(library.teams[0].id, "7");
    let saved: Connection = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    assert_eq!(saved.oauth.unwrap().access_token, "new-access");
}

#[test]
fn github_actions_setup_device_flow_uses_dedicated_client_and_scope() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(request.starts_with("POST /oauth/device/code "), "{request}");
        assert!(
            request.contains("client_id=blora-github-actions"),
            "{request}"
        );
        assert!(
            request.contains("scope=gateway%3Ainvoke%20github_actions%3Amanage"),
            "{request}"
        );
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"device_code":"dev_gh","user_code":"GH12-3456","verification_uri":"http://example/oauth/device","verification_uri_complete":"http://example/oauth/device?user_code=GH12-3456","expires_in":600,"interval":5}"#,
        );

        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(request.starts_with("POST /oauth/token "), "{request}");
        assert!(
            request.contains("client_id=blora-github-actions"),
            "{request}"
        );
        assert!(request.contains("device_code=dev_gh"), "{request}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"access_token":"crh_gh","token_type":"Bearer","expires_in":900,"scope":"gateway:invoke github_actions:manage","api_key_id":42}"#,
        );
    });
    let device = request_device_code_with_client(
        &base,
        GITHUB_ACTIONS_CLIENT_ID,
        GITHUB_ACTIONS_SETUP_SCOPE,
    )
    .unwrap();
    assert_eq!(
        verification_url_with_params(
            &device,
            &[
                ("gh_repo", "acme/app"),
                ("gh_workflow", ".github/workflows/blora.yml")
            ],
        ),
        "http://example/oauth/device?user_code=GH12-3456&gh_repo=acme%2Fapp&gh_workflow=.github%2Fworkflows%2Fblora.yml"
    );
    let DevicePoll::Authorized(credential) =
        poll_device_code_with_client(&base, &device, GITHUB_ACTIONS_CLIENT_ID).unwrap()
    else {
        panic!("expected authorized");
    };
    server.join().unwrap();
    assert_eq!(credential.client_id, "blora-github-actions");
    assert_eq!(credential.scope, "gateway:invoke github_actions:manage");
    assert_eq!(credential.api_key_id.as_deref(), Some("42"));
}

#[test]
fn refresh_uses_credential_client_id() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        assert!(request.starts_with("POST /oauth/token "), "{request}");
        assert!(
            request.contains("client_id=blora-github-actions"),
            "{request}"
        );
        assert!(request.contains("grant_type=refresh_token"), "{request}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"access_token":"new-access","refresh_token":"new-refresh","token_type":"Bearer","expires_in":900,"scope":"gateway:invoke github_actions:manage"}"#,
        );
    });
    let credential = OAuthCredential {
        client_id: "blora-github-actions".into(),
        access_token: "old-access".into(),
        refresh_token: Some("old-refresh".into()),
        expires_at: Some(0),
        scope: "gateway:invoke github_actions:manage".into(),
        api_key_id: None,
    };
    let refreshed = refresh_oauth(&base, &credential).unwrap();
    server.join().unwrap();
    assert_eq!(refreshed.client_id, "blora-github-actions");
    assert_eq!(refreshed.access_token, "new-access");
}

#[test]
fn github_actions_bindings_fetch_and_create_use_bearer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = request.to_ascii_lowercase();
        assert!(
            head.starts_with("get /api/user/github-actions-bindings "),
            "{request}"
        );
        assert!(head.contains("authorization: bearer crh_gh"), "{request}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"serverEnabled":true,"bindings":[{"id":3,"repository":"acme/app","githubLogin":"octocat","apiKeyId":42,"keyName":"My Key","workflowPath":".github/workflows/blora.yml"}],"allowedRepositories":[],"crewrouterBaseUrl":"http://example","oidcAudience":"http://example/oauth/github-actions"}"#,
        );

        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = request.to_ascii_lowercase();
        assert!(
            head.starts_with("post /api/user/github-actions-bindings "),
            "{request}"
        );
        assert!(head.contains("authorization: bearer crh_gh"), "{request}");
        assert!(request.contains("\"repository\":\"acme/app\""), "{request}");
        assert!(request.contains("\"apiKeyId\":42"), "{request}");
        assert!(
            request.contains("\"workflowPath\":\".github/workflows/blora.yml\""),
            "{request}"
        );
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"binding":{"id":3,"repository":"acme/app","githubLogin":"octocat","apiKeyId":42,"keyName":"My Key","workflowPath":".github/workflows/blora.yml"},"bindings":[]}"#,
        );
    });
    let status = fetch_github_actions_bindings(&base, "crh_gh").unwrap();
    assert!(status.server_enabled);
    assert_eq!(status.bindings[0].repository, "acme/app");
    assert_eq!(status.bindings[0].key_name, "My Key");
    let created = create_github_actions_binding(
        &base,
        "crh_gh",
        "acme/app",
        ".github/workflows/blora.yml",
        Some("42"),
        Some("octocat"),
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(created.api_key_id, Some(42));
    assert_eq!(created.github_login, "octocat");
}

#[test]
fn enroll_connector_sends_bearer_and_previous_id() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let base = format!("http://{address}");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        let head = request.to_ascii_lowercase();
        assert!(
            head.starts_with("post /api/user/connectors/enroll "),
            "{request}"
        );
        assert!(
            head.contains("authorization: bearer crh_access"),
            "{request}"
        );
        assert!(
            request.contains("\"previousConnectorId\":\"conn_old\""),
            "{request}"
        );
        assert!(request.contains("\"platform\":\"linux\""), "{request}");
        reply_json(
            &mut stream,
            "200 OK",
            r#"{"connectorId":"conn_new","token":"crc_new","wsUrl":"ws://example/api/connectors/ws","replacedConnectorId":"conn_old"}"#,
        );
    });
    let enrollment = enroll_connector(
        &base,
        "crh_access",
        "workstation",
        "linux",
        "0.1.0",
        Some("conn_old"),
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(enrollment.connector_id, "conn_new");
    assert_eq!(enrollment.token, "crc_new");
    assert_eq!(
        enrollment.replaced_connector_id.as_deref(),
        Some("conn_old")
    );
    assert!(!format!("{enrollment:?}").contains("crc_new"));
}
