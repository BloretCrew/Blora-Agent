// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Web search and page-fetch execution shared by text and outcome dispatch.

use crate::{ToolServices, arguments::required_str, text_output};
use blora_exec::LocalBackend;
use blora_types::{BloraError, Result};
use serde_json::Value;

pub(super) fn execute(
    backend: &LocalBackend,
    name: &str,
    arguments: &Value,
    services: &ToolServices,
) -> Result<String> {
    match name {
        "web_search" => {
            backend
                .policy()
                .require(backend.policy().network(), "web_search")?;
            let config = services.search.as_ref().ok_or_else(|| {
                BloraError::Other("web_search is not configured for this agent".to_owned())
            })?;
            let query = required_str(arguments, "query")?;
            let limit = arguments
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(8, |n| n as usize);
            let hits = blora_web::search(config, query, limit)?;
            Ok(blora_web::format_hits(config.backend, query, &hits))
        }
        "web_fetch" => {
            let url = required_str(arguments, "url")?;
            backend
                .policy()
                .require(backend.policy().network(), &format!("web_fetch {url}"))?;
            let options = services.fetch.as_ref().ok_or_else(|| {
                BloraError::Other("web_fetch is not configured for this agent".to_owned())
            })?;
            let page = blora_web::fetch(url, options)?;
            let body = text_output::page_lines(&page.text, arguments);
            Ok(format!(
                "<web_page url=\"{}\" content_type=\"{}\"{}>\n{body}\n</web_page>",
                page.url,
                page.content_type,
                if page.truncated {
                    " truncated=\"true\""
                } else {
                    ""
                }
            ))
        }
        _ => Err(BloraError::Other(format!("unknown web tool: {name}"))),
    }
}
