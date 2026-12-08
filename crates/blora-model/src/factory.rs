// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::{
    AnthropicProvider, CrewRouterProvider, GeminiProvider, MockProvider, OpenAiProvider,
    PassportProvider, Provider, ResponsesProvider,
};

/// Build a provider from `BLORA_PROVIDER` or an explicit name.
/// Comma-separated names become a fallback chain (`openai,anthropic`).
#[must_use]
pub fn make_provider(force_mock: bool, name: &str) -> Box<dyn Provider> {
    let mut chain = make_providers(force_mock, name);
    if chain.len() == 1 {
        chain.remove(0)
    } else {
        Box::new(FallbackProvider { inner: chain })
    }
}

#[must_use]
pub fn make_providers(force_mock: bool, name: &str) -> Vec<Box<dyn Provider>> {
    resolve_provider_chain(force_mock, name, None)
}

/// Whether the TUI/server should use the mock adapter.
///
/// Only enabled when the caller explicitly selects the `mock` provider.
/// Unauthenticated or unconfigured real providers must fail explicitly
/// instead of silently falling back to mock responses.
#[must_use]
pub fn should_auto_mock(requested: &str, _user_token: Option<&str>) -> bool {
    requested.trim().eq_ignore_ascii_case("mock")
}

fn is_passport_alias(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "blora" | "passport" | "bloret-passport"
    )
}

/// Resolve the provider chain for an optional logged-in PassPort user.
///
/// Default provider is Bloret PassPort (`blora`). An explicit request or
/// `BLORA_PROVIDER` overrides it.
#[must_use]
pub fn resolve_provider_chain(
    force_mock: bool,
    requested: &str,
    user_token: Option<&str>,
) -> Vec<Box<dyn Provider>> {
    if force_mock {
        return vec![Box::new(MockProvider::new())];
    }
    let explicit = !requested.trim().is_empty();
    let spec = if explicit {
        requested.to_owned()
    } else {
        std::env::var("BLORA_PROVIDER").unwrap_or_else(|_| "blora".to_owned())
    };
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            name if is_passport_alias(name) => out.push(
                user_token
                    .and_then(passport_provider)
                    .unwrap_or_else(|| {
                        Box::new(UnconfiguredProvider::new(
                            "blora",
                            "未登录 Bloret PassPort 且未配置 API Key，请先使用 /login 登录或通过 /provider 配置供应商",
                        ))
                    }),
            ),
            _ => out.push(one(part)),
        }
    }
    if out.is_empty() {
        out.push(Box::new(UnconfiguredProvider::new(
            "none",
            "未配置任何可用的模型供应商，请先使用 /login 登录或通过 /provider 配置供应商",
        )));
    }
    out
}

fn passport_provider(user_token: &str) -> Option<Box<dyn Provider>> {
    let user_token = user_token.trim();
    if user_token.is_empty() {
        return None;
    }
    Some(Box::new(PassportProvider::from_bearer(user_token)))
}

fn one(kind: &str) -> Box<dyn Provider> {
    if kind.eq_ignore_ascii_case("crewrouter") {
        if let Ok(Some(connection)) = blora_crewrouter::load_connection() {
            return Box::new(CrewRouterProvider { connection });
        }
        return Box::new(InvalidCrewRouterProvider);
    }
    if let Some(saved) = blora_catalog::find_saved(kind) {
        return saved_provider(&saved);
    }
    match kind.to_ascii_lowercase().as_str() {
        "mock" => Box::new(MockProvider::new()),
        "anthropic" | "claude" => AnthropicProvider::from_env()
            .map(|provider| Box::new(provider) as Box<dyn Provider>)
            .unwrap_or_else(|err| {
                Box::new(UnconfiguredProvider::new(
                    "anthropic",
                    format!("Anthropic 供应商未配置或不可用：{err}"),
                ))
            }),
        "responses" => ResponsesProvider::from_env()
            .map(|provider| Box::new(provider) as Box<dyn Provider>)
            .unwrap_or_else(|err| {
                Box::new(UnconfiguredProvider::new(
                    "responses",
                    format!("Responses 供应商未配置或不可用：{err}"),
                ))
            }),
        "gemini" | "google" => GeminiProvider::from_env()
            .map(|provider| Box::new(provider) as Box<dyn Provider>)
            .unwrap_or_else(|err| {
                Box::new(UnconfiguredProvider::new(
                    "gemini",
                    format!("Gemini 供应商未配置或不可用：{err}"),
                ))
            }),
        other => OpenAiProvider::from_env()
            .map(|provider| Box::new(provider) as Box<dyn Provider>)
            .unwrap_or_else(|err| {
                Box::new(UnconfiguredProvider::new(
                    other,
                    format!("供应商 {other} 未配置或不可用：{err}"),
                ))
            }),
    }
}

struct UnconfiguredProvider {
    name: String,
    message: String,
}

impl UnconfiguredProvider {
    fn new(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
        }
    }
}

impl Provider for UnconfiguredProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn complete(
        &self,
        _: &crate::CompletionRequest,
        _: &blora_types::CancelToken,
        _: &mut dyn FnMut(crate::StreamEvent) -> blora_types::Result<()>,
    ) -> blora_types::Result<crate::Completion> {
        Err(blora_types::BloraError::provider(self.message.clone()))
    }
}

struct InvalidCrewRouterProvider;
impl Provider for InvalidCrewRouterProvider {
    fn name(&self) -> &str {
        "crewrouter"
    }
    fn complete(
        &self,
        _: &crate::CompletionRequest,
        _: &blora_types::CancelToken,
        _: &mut dyn FnMut(crate::StreamEvent) -> blora_types::Result<()>,
    ) -> blora_types::Result<crate::Completion> {
        Err(blora_types::BloraError::provider(
            "未连接 CrewRouter：请在供应商列表中配置实例地址和 API Key",
        ))
    }
}

fn saved_provider(saved: &blora_catalog::SavedProvider) -> Box<dyn Provider> {
    let model = saved
        .models
        .first()
        .map(|m| m.id.as_str())
        .unwrap_or("gpt-4o-mini");
    let openai_base = blora_catalog::openai_base_candidates(&saved.base_url)
        .into_iter()
        .find(|base| base.ends_with("/v1"))
        .unwrap_or_else(|| saved.base_url.clone());
    match saved.format {
        blora_catalog::MessageFormat::Anthropic => Box::new(AnthropicProvider {
            base_url: saved.base_url.clone(),
            api_key: saved.api_key.clone(),
            model: model.to_owned(),
        }),
        blora_catalog::MessageFormat::Gemini => Box::new(GeminiProvider {
            api_key: saved.api_key.clone(),
            model: model.to_owned(),
            base_url: saved.base_url.clone(),
        }),
        blora_catalog::MessageFormat::Responses => Box::new(ResponsesProvider {
            base_url: openai_base,
            api_key: saved.api_key.clone(),
            model: model.to_owned(),
        }),
        blora_catalog::MessageFormat::Openai => Box::new(OpenAiProvider::with_identity(
            saved.id.clone(),
            openai_base,
            saved.api_key.clone(),
            model,
        )),
    }
}

struct FallbackProvider {
    inner: Vec<Box<dyn Provider>>,
}

impl Provider for FallbackProvider {
    fn name(&self) -> &str {
        self.inner
            .first()
            .map(AsRef::as_ref)
            .map(Provider::name)
            .unwrap_or("none")
    }

    fn complete(
        &self,
        request: &crate::CompletionRequest,
        cancel: &blora_types::CancelToken,
        on_event: &mut dyn FnMut(crate::StreamEvent) -> blora_types::Result<()>,
    ) -> blora_types::Result<crate::Completion> {
        let mut last = None;
        for (index, provider) in self.inner.iter().enumerate() {
            match provider.complete(request, cancel, on_event) {
                Ok(completion) => return Ok(completion),
                Err(blora_types::BloraError::Cancelled) => {
                    return Err(blora_types::BloraError::Cancelled);
                }
                Err(err) if index + 1 < self.inner.len() => last = Some(err),
                Err(err) => return Err(err),
            }
        }
        Err(last.unwrap_or_else(|| blora_types::BloraError::provider("no providers configured")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_force_wins() {
        assert_eq!(make_provider(true, "openai").name(), "mock");
    }

    #[test]
    fn comma_chain_uses_first_name() {
        assert_eq!(make_provider(true, "openai,anthropic").name(), "mock");
        let chain = make_providers(true, "openai,anthropic");
        assert_eq!(chain.len(), 1);
    }

    #[test]
    fn logged_in_user_defaults_to_blora() {
        let chain = resolve_provider_chain(false, "", Some("tok"));
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].name(), "blora");
    }

    #[test]
    fn logged_in_user_keeps_explicit_provider() {
        // Explicit non-blora request wins over the login default.
        let chain = resolve_provider_chain(false, "mock", Some("tok"));
        assert_eq!(chain[0].name(), "mock");
    }

    #[test]
    fn anonymous_session_does_not_auto_mock() {
        let chain = resolve_provider_chain(false, "", None);
        assert_eq!(chain[0].name(), "blora");
        let err = chain[0]
            .complete(
                &crate::CompletionRequest {
                    model: String::new(),
                    messages: Vec::new(),
                    tools: Vec::new(),
                    max_output_tokens: None,
                    cache_key: None,
                    response_format: None,
                    tool_choice: None,
                    capabilities: Default::default(),
                },
                &blora_types::CancelToken::new(),
                &mut |_| Ok(()),
            )
            .unwrap_err();
        assert!(matches!(err, blora_types::BloraError::Provider(_)), "{err:?}");
        let logged_in = resolve_provider_chain(false, "", Some("tok"));
        assert_eq!(logged_in[0].name(), "blora");
    }

    #[test]
    fn auto_mock_only_triggers_for_explicit_mock() {
        assert!(!should_auto_mock("", None));
        assert!(!should_auto_mock("blora", None));
        assert!(!should_auto_mock("crewrouter", None));
        assert!(!should_auto_mock("openai", None));
        assert!(!should_auto_mock("", Some("tok")));
        assert!(should_auto_mock("mock", None));
        assert!(should_auto_mock("MOCK", Some("tok")));
    }

    #[test]
    fn blora_alias_names_resolve() {
        for name in ["blora", "passport", "bloret-passport"] {
            let chain = resolve_provider_chain(false, name, Some("tok"));
            assert_eq!(chain[0].name(), "blora", "alias {name}");
        }
    }
}
