use crate::view::RoutingConfirmation;
use blora_crewrouter::{ApiKeyInfo, Client, Connection, load_connection, save_connection};
use blora_runtime::Runtime;
use blora_types::SessionId;

fn check_binding(
    connection: &Connection,
    key: &ApiKeyInfo,
    confirm: &RoutingConfirmation,
) -> Result<bool, &'static str> {
    if key.id != confirm.key_id || !key.is_owner {
        return Err("目标 CrewRouter Key 已不可访问或不再属于当前账户；未更新队列");
    }
    let oauth_key = connection
        .oauth
        .as_ref()
        .and_then(|oauth| oauth.api_key_id.as_deref());
    let oauth_binding = oauth_key == Some(confirm.key_id.as_str());
    let direct_match = key.key_value.as_deref() == Some(connection.api_key.as_str());
    let harness_binding =
        confirm.harness.is_some() && connection.key_id.as_deref() == Some(confirm.key_id.as_str());
    if !direct_match && !harness_binding && !oauth_binding {
        return Err("当前凭据与确认的 CrewRouter Key 不匹配；未更新路由");
    }
    if confirm.harness.is_none()
        && connection
            .key_id
            .as_deref()
            .or(oauth_key)
            .is_some_and(|bound| bound != confirm.key_id)
    {
        return Err("连接绑定的 Key 已变化；未更新路由");
    }
    Ok(oauth_binding)
}

pub(in crate::provider_dialog) fn confirm_route(
    confirm: RoutingConfirmation,
    runtime: &Runtime,
    session: Option<&SessionId>,
) -> Result<String, String> {
    let mut connection = load_connection()
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "CrewRouter 连接已删除".to_owned())?;
    let client = Client::new(connection.clone());
    let key = client
        .list_keys()
        .ok()
        .and_then(|keys| {
            keys.into_iter()
                .find(|key| key.id == confirm.key_id && key.is_owner)
        })
        .ok_or_else(|| "目标 CrewRouter Key 已不可访问或不再属于当前账户；未更新队列".to_owned())?;
    let oauth_binding = check_binding(&connection, &key, &confirm)?;
    let harness = confirm
        .harness
        .as_deref()
        .or(oauth_binding.then_some("deepseek_harness"));
    if let Some(harness) = harness {
        client.set_harness_model(&confirm.key_id, harness, Some(&confirm.model_id))
    } else {
        client.set_key_models(&confirm.key_id, &confirm.queue)
    }
    .map_err(|error| format!("CrewRouter 模型队列更新失败（需 keys.write）：{error}"))?;
    if confirm.harness.is_none() {
        connection.key_id = Some(confirm.key_id);
    }
    save_connection(&connection)
        .map_err(|error| format!("模型路由已更新，但无法保存连接配置：{error}"))?;
    if let Some(session) = session
        && let Err(error) = runtime.set_session_routing(session, "crewrouter", confirm.model_id)
    {
        return Ok(format!("Key 路由已更新，但会话路由更新失败：{error}"));
    }
    let scope = if confirm.harness.is_some() {
        "DeepSeek Harness 专属模型绑定"
    } else {
        "默认模型队列"
    };
    Ok(format!(
        "已更新 CrewRouter Key「{}」的{scope}",
        confirm.key_name
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_rejects_stale_key_bindings_and_keys_without_ownership() {
        let mut connection = Connection {
            base_url: String::new(),
            api_key: "local".into(),
            key_id: Some("other".into()),
            oauth: None,
        };
        let mut confirmation = RoutingConfirmation {
            model_id: "model".into(),
            key_id: "target".into(),
            key_name: String::new(),
            queue: Vec::new(),
            harness: None,
        };
        let mut key: ApiKeyInfo = serde_json::from_value(
            serde_json::json!({"id":"target","name":"test","key_value":"local","is_owner":true}),
        )
        .unwrap();
        assert!(check_binding(&connection, &key, &confirmation).is_err());
        connection.key_id = Some("target".into());
        assert_eq!(check_binding(&connection, &key, &confirmation), Ok(false));
        key.key_value = None;
        assert!(check_binding(&connection, &key, &confirmation).is_err());
        confirmation.harness = Some("deepseek_harness".into());
        assert_eq!(check_binding(&connection, &key, &confirmation), Ok(false));
        key.is_owner = false;
        assert!(check_binding(&connection, &key, &confirmation).is_err());
    }
}
