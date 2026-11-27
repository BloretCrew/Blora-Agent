// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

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
