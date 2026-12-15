// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! MCP resource and prompt built-in tool execution.

use super::*;

impl Runtime {
    pub(super) fn mcp_tools(
        &self,
        name: &str,
        arguments: &Value,
        mcp: Option<&crate::mcp::McpManager>,
    ) -> Result<String> {
        let manager =
            mcp.ok_or_else(|| BloraError::Other("no MCP servers configured".to_owned()))?;
        match name {
            "mcp_list_resources" => {
                manager.list_resources(arguments.get("server").and_then(Value::as_str))
            }
            "mcp_read_resource" => {
                let server = arguments
                    .get("server")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        BloraError::Other("mcp_read_resource needs server".to_owned())
                    })?;
                let uri = arguments
                    .get("uri")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BloraError::Other("mcp_read_resource needs uri".to_owned()))?;
                manager.read_resource(server, uri)
            }
            "mcp_list_prompts" => {
                manager.list_prompts(arguments.get("server").and_then(Value::as_str))
            }
            "mcp_get_prompt" => {
                let server = arguments
                    .get("server")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BloraError::Other("mcp_get_prompt needs server".to_owned()))?;
                let prompt_name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BloraError::Other("mcp_get_prompt needs name".to_owned()))?;
                manager.get_prompt(
                    server,
                    prompt_name,
                    arguments.get("arguments").unwrap_or(&Value::Null),
                )
            }
            _ => Err(BloraError::Other(format!(
                "unknown MCP catalog tool: {name}"
            ))),
        }
    }
}
