// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

pub(crate) fn fallback_username(workspace: &std::path::Path) -> String {
    if let Ok(output) = std::process::Command::new("git")
        .args(["config", "user.name"])
        .current_dir(workspace)
        .output()
        && output.status.success()
    {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !name.is_empty() {
            return name;
        }
    }
    ["USER", "USERNAME", "LOGNAME"]
        .into_iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "you".to_owned())
}

pub(crate) struct AccountStartup {
    pub(crate) logged_in: bool,
    pub(crate) username: String,
    pub(crate) error: Option<String>,
}

fn resolve_account_startup(
    connection: blora_types::Result<Option<blora_crewrouter::Connection>>,
    fallback: String,
) -> AccountStartup {
    match connection {
        Ok(Some(connection)) if connection.has_credentials() => {
            let username = connection
                .account_username
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or(fallback);
            AccountStartup {
                logged_in: true,
                username,
                error: None,
            }
        }
        Ok(_) => AccountStartup {
            logged_in: false,
            username: fallback,
            error: None,
        },
        Err(error) => AccountStartup {
            logged_in: false,
            username: fallback,
            error: Some(format!("读取 CrewRouter 账号配置失败：{error}")),
        },
    }
}

pub(crate) fn startup_account(workspace: &std::path::Path) -> AccountStartup {
    resolve_account_startup(
        blora_crewrouter::load_connection(),
        fallback_username(workspace),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(
        api_key: &str,
        oauth: Option<blora_crewrouter::OAuthCredential>,
    ) -> blora_crewrouter::Connection {
        blora_crewrouter::Connection {
            base_url: "https://crewrouter.example.com".to_owned(),
            api_key: api_key.to_owned(),
            key_id: None,
            oauth,
            account_username: None,
        }
    }

    #[test]
    fn startup_uses_saved_crewrouter_connection_and_account_name() {
        let mut saved = connection("key", None);
        saved.account_username = Some("alice".to_owned());
        let startup = resolve_account_startup(Ok(Some(saved)), "fallback".to_owned());
        assert!(startup.logged_in);
        assert_eq!(startup.username, "alice");
        assert_eq!(startup.error, None);

        let startup =
            resolve_account_startup(Ok(Some(connection("", None))), "fallback".to_owned());
        assert!(!startup.logged_in);
        assert_eq!(startup.username, "fallback");
        assert_eq!(startup.error, None);
    }

    #[test]
    fn startup_without_connection_keeps_default_identity_and_no_error() {
        let startup = resolve_account_startup(Ok(None), "you".to_owned());
        assert!(!startup.logged_in);
        assert_eq!(startup.username, "you");
        assert_eq!(startup.error, None);
    }
}
