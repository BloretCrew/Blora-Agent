// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session-independent display preferences shared by local and daemon TUI backends.

pub trait DisplayPreferencesBackend {
    fn reduce_motion(&self) -> Result<bool, String>;
    fn set_reduce_motion(&self, enabled: bool) -> Result<(), String>;
    fn message_roles(&self) -> Result<bool, String>;
    fn set_message_roles(&self, enabled: bool) -> Result<(), String>;
    fn sidebar_mode(&self) -> Result<String, String>;
    fn set_sidebar_mode(&self, mode: &str) -> Result<(), String>;
    fn sidebar_attention_scope(&self) -> Result<String, String>;
    fn set_sidebar_attention_scope(&self, scope: &str) -> Result<(), String>;
}

impl DisplayPreferencesBackend for blora_runtime::Runtime {
    fn reduce_motion(&self) -> Result<bool, String> {
        blora_runtime::Runtime::tui_reduce_motion(self).map_err(|error| error.to_string())
    }

    fn set_reduce_motion(&self, enabled: bool) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_reduce_motion(self, enabled)
            .map_err(|error| error.to_string())
    }

    fn message_roles(&self) -> Result<bool, String> {
        blora_runtime::Runtime::tui_message_roles(self).map_err(|error| error.to_string())
    }

    fn set_message_roles(&self, enabled: bool) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_message_roles(self, enabled)
            .map_err(|error| error.to_string())
    }

    fn sidebar_mode(&self) -> Result<String, String> {
        blora_runtime::Runtime::tui_sidebar_mode(self).map_err(|error| error.to_string())
    }

    fn set_sidebar_mode(&self, mode: &str) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_sidebar_mode(self, mode).map_err(|error| error.to_string())
    }

    fn sidebar_attention_scope(&self) -> Result<String, String> {
        blora_runtime::Runtime::tui_sidebar_attention_scope(self).map_err(|error| error.to_string())
    }

    fn set_sidebar_attention_scope(&self, scope: &str) -> Result<(), String> {
        blora_runtime::Runtime::set_tui_sidebar_attention_scope(self, scope)
            .map_err(|error| error.to_string())
    }
}

impl DisplayPreferencesBackend for crate::daemon_client::DaemonClient {
    fn reduce_motion(&self) -> Result<bool, String> {
        self.tui_preferences()
            .map(|preferences| preferences.reduce_motion)
            .map_err(|error| error.to_string())
    }

    fn set_reduce_motion(&self, enabled: bool) -> Result<(), String> {
        self.update_tui_preferences(Some(enabled), None, None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn message_roles(&self) -> Result<bool, String> {
        self.tui_preferences()
            .map(|preferences| preferences.message_roles)
            .map_err(|error| error.to_string())
    }

    fn set_message_roles(&self, enabled: bool) -> Result<(), String> {
        self.update_tui_preferences(None, Some(enabled), None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn sidebar_mode(&self) -> Result<String, String> {
        self.tui_preferences()
            .map(|preferences| preferences.sidebar_mode)
            .map_err(|error| error.to_string())
    }

    fn set_sidebar_mode(&self, mode: &str) -> Result<(), String> {
        self.update_tui_sidebar_preferences(Some(mode), None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn sidebar_attention_scope(&self) -> Result<String, String> {
        self.tui_preferences()
            .map(|preferences| preferences.sidebar_attention_scope)
            .map_err(|error| error.to_string())
    }

    fn set_sidebar_attention_scope(&self, scope: &str) -> Result<(), String> {
        self.update_tui_sidebar_preferences(None, Some(scope))
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_storage::SqliteStore;
    use std::io::{Read, Write};

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            stream.read_exact(&mut byte).unwrap();
            bytes.push(byte[0]);
        }
        let headers = String::from_utf8_lossy(&bytes);
        let body_len = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let start = bytes.len();
        bytes.resize(start + body_len, 0);
        stream.read_exact(&mut bytes[start..]).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn daemon_display_preferences_get_and_patch_only_requested_fields() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let cases = [
                (
                    "GET /health",
                    None,
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "GET /api/tui/preferences",
                    None,
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":4}"#,
                ),
                (
                    "GET /api/tui/preferences",
                    None,
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":4}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    Some("reduce_motion"),
                    r#"{"reduce_motion":true,"message_roles":true,"onboarding_version":4}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    Some("message_roles"),
                    r#"{"reduce_motion":true,"message_roles":false,"sidebar_mode":"status","sidebar_attention_scope":"all","onboarding_version":4}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    Some("sidebar_mode"),
                    r#"{"reduce_motion":true,"message_roles":false,"sidebar_mode":"tabs","sidebar_attention_scope":"all","onboarding_version":4}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    Some("sidebar_attention_scope"),
                    r#"{"reduce_motion":true,"message_roles":false,"sidebar_mode":"tabs","sidebar_attention_scope":"current-project","onboarding_version":4}"#,
                ),
            ];
            for (path, changed_field, response) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(request.starts_with(path), "{request}");
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer prefs-token")
                );
                if path.starts_with("POST") {
                    let body: serde_json::Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    match changed_field.unwrap() {
                        "reduce_motion" => {
                            assert_eq!(body["reduce_motion"], true);
                            assert!(body["message_roles"].is_null());
                        }
                        "message_roles" => {
                            assert!(body["reduce_motion"].is_null());
                            assert_eq!(body["message_roles"], false);
                        }
                        "sidebar_mode" => {
                            assert_eq!(body["sidebar_mode"], "tabs");
                            assert!(body["sidebar_attention_scope"].is_null());
                        }
                        "sidebar_attention_scope" => {
                            assert!(body["sidebar_mode"].is_null());
                            assert_eq!(body["sidebar_attention_scope"], "current-project");
                        }
                        _ => unreachable!(),
                    }
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
        });
        let client = crate::daemon_client::DaemonClient::connect_with_token(
            endpoint,
            Some("prefs-token".to_owned()),
        )
        .unwrap();
        assert!(!DisplayPreferencesBackend::reduce_motion(&client).unwrap());
        assert!(DisplayPreferencesBackend::message_roles(&client).unwrap());
        DisplayPreferencesBackend::set_reduce_motion(&client, true).unwrap();
        DisplayPreferencesBackend::set_message_roles(&client, false).unwrap();
        DisplayPreferencesBackend::set_sidebar_mode(&client, "tabs").unwrap();
        DisplayPreferencesBackend::set_sidebar_attention_scope(&client, "current-project").unwrap();
        server.join().unwrap();
    }

    #[test]
    fn runtime_display_preferences_read_and_update_both_fields() {
        let runtime = blora_runtime::Runtime::new(SqliteStore::open_in_memory().unwrap());
        assert!(!DisplayPreferencesBackend::reduce_motion(&runtime).unwrap());
        assert!(DisplayPreferencesBackend::message_roles(&runtime).unwrap());
        DisplayPreferencesBackend::set_reduce_motion(&runtime, true).unwrap();
        DisplayPreferencesBackend::set_message_roles(&runtime, false).unwrap();
        assert!(DisplayPreferencesBackend::reduce_motion(&runtime).unwrap());
        assert!(!DisplayPreferencesBackend::message_roles(&runtime).unwrap());
        assert_eq!(
            DisplayPreferencesBackend::sidebar_mode(&runtime).unwrap(),
            "status"
        );
        assert_eq!(
            DisplayPreferencesBackend::sidebar_attention_scope(&runtime).unwrap(),
            "all"
        );
        DisplayPreferencesBackend::set_sidebar_mode(&runtime, "projects").unwrap();
        DisplayPreferencesBackend::set_sidebar_attention_scope(&runtime, "current-project")
            .unwrap();
        assert_eq!(
            DisplayPreferencesBackend::sidebar_mode(&runtime).unwrap(),
            "projects"
        );
        assert_eq!(
            DisplayPreferencesBackend::sidebar_attention_scope(&runtime).unwrap(),
            "current-project"
        );
    }
}
