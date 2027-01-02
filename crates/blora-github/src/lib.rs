// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! GitHub Actions entry for Blora Agent.
//!
//! A repository collaborator mentions `/blora`, `/ba`, or `@blora`. The workflow
//! runs `blora github run`, which reads the comment and lets that request decide
//! whether to reply, edit, push, or open a pull request.

mod api;
mod attach;
mod auth;
mod context;
mod error;
mod event;
mod exchange;
mod git;
mod http;
mod mention;
mod prompt;
mod run;
mod workflow;

pub use api::GithubApi;
pub use auth::{
    AuthConfig, AuthSource, OidcTrustPolicy, ResolvedToken, TokenCache, TokenProvider,
    create_github_app_jwt, create_github_app_jwt_with_key, exchange_github_app_token,
    exchange_github_app_token_details, github_actions_oidc_token, resolve_token,
    resolve_token_with_details, validate_github_app_private_key, verify_github_actions_oidc,
    verify_github_actions_oidc_remote, verify_github_actions_oidc_with_jwks_url,
    verify_github_actions_oidc_with_policy,
};
pub use error::{GithubError, GithubErrorKind, redact};
pub use exchange::{
    ExchangeConfig, ExchangeError, ExchangeErrorKind, ExchangeResponse, ExchangeService,
};
pub use git::{CommandRepo, Repo};
pub use http::{
    Clock, Http, HttpRequest, HttpResponse, RetryRuntime, SystemClock, SystemRetryRuntime, UreqHttp,
};
pub use mention::DEFAULT_MENTIONS;
pub use run::{AgentDriver, AgentRequest, AgentResponse, Config, Report, Status, execute};
pub use workflow::{
    WorkflowOptions, install_instructions, install_instructions_for, install_workflow,
    install_workflow_at, render_workflow,
};
