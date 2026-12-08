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
        let mut req = [0u8; 2048];
        let _ = stream.read(&mut req).unwrap();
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
        let mut req = [0u8; 4096];
        let n = stream.read(&mut req).unwrap();
        let head = String::from_utf8_lossy(&req[..n]);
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
        let mut request = [0u8; 8192];
        let n = stream.read(&mut request).unwrap();
        let head = String::from_utf8_lossy(&request[..n]);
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
        let mut request = [0u8; 4096];
        let n = stream.read(&mut request).unwrap();
        let head = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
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
