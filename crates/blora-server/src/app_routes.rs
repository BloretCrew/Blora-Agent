// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Composition of the HTTP application routes and shared middleware.

use super::*;
use crate::{
    AppState, agents_api, assets, attachments, auth_api, auth_policy, browser_api, channels,
    client_state_api, connector, daemon_api, github_oidc_api, marketplace_api, network_api,
    process_api, run_controls, session_clients, session_collection, session_controls,
    session_events, session_lifecycle_api, session_runs, system_api, tasks_api, teams_api,
    update_api, usage_api, websocket, workbench,
};
use axum::Router;

pub(super) fn build(
    state: AppState,
    instance_id: Option<String>,
    channels_mgr: Option<std::sync::Arc<channels::ChannelManager>>,
) -> Router {
    let mut router = Router::new()
        .merge(workbench::routes())
        .merge(browser_api::routes())
        .merge(connector::routes())
        .route(
            "/health",
            get(move || system_api::health(instance_id.clone())),
        )
        .route("/daemon/status", get(daemon_api::status))
        .route("/daemon/stop", post(daemon_api::stop))
        .route("/daemon/maintenance", post(daemon_api::maintenance))
        .route("/api/update/status", get(update_api::status))
        .route("/api/update/check", post(update_api::check))
        .route("/api/update/apply", post(update_api::apply))
        .route("/api/update/rollback", post(update_api::rollback))
        .route(
            "/api/update/config",
            axum::routing::put(update_api::update_config),
        )
        .route(
            "/daemon/network",
            get(network_api::read).put(network_api::update),
        )
        .route("/daemon/network/pairing", post(network_api::create_pairing))
        .route(
            "/daemon/network/revoke-sessions",
            post(network_api::revoke_sessions),
        )
        .route(
            "/daemon/network/clear-failures",
            post(network_api::clear_failures),
        )
        .route("/lan-login", get(network_api::login_page))
        .route("/api/lan-login", post(network_api::login))
        .route(
            "/daemon/desktop/ticket",
            post(crate::desktop_auth::create_ticket),
        )
        .route("/desktop/session", get(crate::desktop_auth::exchange))
        .route(
            "/exchange_github_app_token",
            post(github_oidc_api::exchange).layer(axum::Extension(github_oidc_api::service())),
        )
        .route("/vendor/{*path}", get(assets::vendor_asset))
        .route("/", get(assets::index))
        .route("/blora-agent.js", get(assets::blora_agent_js))
        .route("/blora-agent-watch.js", get(assets::blora_agent_watch_js))
        .route("/blora-agent.css", get(assets::blora_agent_css))
        .route("/blora-agent-watch.css", get(assets::blora_agent_watch_css))
        .route("/blora-ui.js", get(assets::blora_ui_js))
        .route("/blora-ui-charts.js", get(assets::blora_ui_charts_js))
        .route("/blora-ui.css", get(assets::blora_ui_css))
        .route("/blora-ui-glass.js", get(assets::blora_ui_glass_js))
        .route("/js/liquid-optics.js", get(assets::liquid_optics_js))
        .route("/js/liquid-switch.js", get(assets::liquid_switch_js))
        .route("/ba-right-panel.js", get(assets::ba_right_panel_js))
        .route("/ba-settings.js", get(assets::ba_settings_js))
        .route("/ba-snowluma.js", get(assets::ba_snowluma_js))
        .route("/ba-settings.css", get(assets::ba_settings_css))
        .route("/ba-group.js", get(assets::ba_group_js))
        .route("/ba-group.css", get(assets::ba_group_css))
        .route("/ba-pty.js", get(assets::ba_pty_js))
        .route("/ba-browser.js", get(assets::ba_browser_js))
        .route(
            "/ba-browser-geometry.js",
            get(assets::ba_browser_geometry_js),
        )
        .route("/ba-browser.css", get(assets::ba_browser_css))
        .route(
            "/blora-local-adapter.js",
            get(assets::blora_local_adapter_js),
        )
        .route("/dom.js", get(assets::dom_js))
        .route("/i18n.js", get(assets::i18n_js))
        .route("/blora-dialog.js", get(assets::blora_dialog_js))
        .route("/blora-foundation.js", get(assets::blora_foundation_js))
        .route("/scheme-transition.js", get(assets::scheme_transition_js))
        .route("/blora-select-icons.js", get(assets::blora_select_icons_js))
        .route("/themes.css", get(assets::themes_css))
        .route("/liquid-glass.css", get(assets::liquid_glass_css))
        .route(
            "/model-library-filter.css",
            get(assets::model_library_filter_css),
        )
        .route(
            "/model-library-filter-bar.js",
            get(assets::model_library_filter_bar_js),
        )
        .route("/vendor/marked.min.js", get(assets::vendor_marked_js))
        .route("/vendor/xterm/xterm.js", get(assets::vendor_xterm_js))
        .route("/vendor/xterm/xterm.css", get(assets::vendor_xterm_css))
        .route(
            "/vendor/xterm/addon-fit.js",
            get(assets::vendor_xterm_addon_fit_js),
        )
        .route(
            "/vendor/fluent-icons.js",
            get(assets::vendor_fluent_icons_js),
        )
        .route(
            "/vendor/fluent-icons.css",
            get(assets::vendor_fluent_icons_css),
        )
        .route("/brand/avatar.png", get(assets::brand_avatar))
        .route("/brand/avatar.jpg", get(assets::brand_avatar_jpg))
        .route("/ICO.jpg", get(assets::brand_avatar_jpg))
        .route("/favicon.ico", get(assets::favicon))
        .route("/auth/start", get(auth_api::passport_start))
        .route("/api/auth/url", get(auth_api::passport_url))
        .route("/api/auth/device", get(auth_api::passport_device))
        .route(
            "/api/auth/device/poll",
            post(auth_api::passport_device_poll),
        )
        .route(
            "/api/auth/device/cancel",
            post(auth_api::passport_device_cancel),
        )
        .route("/auth/callback", get(auth_api::passport_callback))
        .route("/api/auth/me", get(auth_api::auth_me))
        .route("/api/auth/logout", post(auth_api::auth_logout))
        .merge(session_collection::routes())
        .merge(session_controls::routes())
        .merge(teams_api::routes())
        .merge(process_api::routes())
        .route("/api/mcp/servers", get(system_api::mcp_servers))
        .route("/api/mcp/metrics", get(system_api::mcp_metrics))
        .merge(attachments::routes())
        .merge(session_runs::routes())
        .merge(session_clients::routes())
        .merge(session_events::routes())
        .merge(session_lifecycle_api::routes())
        .merge(run_controls::routes())
        .merge(agents_api::routes())
        .route("/api/usage", get(usage_api::usage))
        .route("/api/usage/activity", get(usage_api::usage_activity))
        .route("/api/plugins", get(system_api::plugins))
        .merge(tasks_api::routes())
        .route(
            "/api/workspace/file",
            get(workbench::workspace_file).put(workbench::write_workspace_file),
        )
        .route("/api/workspace/media", get(workbench::workspace_media))
        .route("/api/settings", get(system_api::settings))
        .route(
            "/api/web-access",
            get(web_access_api::read).put(web_access_api::update),
        )
        .route(
            "/api/tui/preferences",
            get(client_state_api::tui_preferences).post(client_state_api::update_tui_preferences),
        )
        .route(
            "/api/tui/permission-shadow/{candidate_id}",
            post(client_state_api::label_shadow_evaluation),
        )
        .route(
            "/api/sessions/{id}/tui/editor-workspace",
            get(client_state_api::session_editor_workspace)
                .put(client_state_api::update_session_editor_workspace),
        )
        .route("/api/login", post(auth_api::login))
        .route(
            "/api/marketplace",
            get(marketplace_api::marketplace).post(marketplace_api::install_market_plugin),
        )
        .route("/ws", get(websocket::upgrade))
        .merge(terminal_routes());
    if let Some(mgr) = channels_mgr {
        router = router.merge(channels::routes(mgr));
    }
    router
        .layer(CorsLayer::new())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_policy::gateway_auth,
        ))
        .with_state(state)
}

#[cfg(unix)]
fn terminal_routes() -> Router<AppState> {
    crate::terminal_api::routes()
}

#[cfg(not(unix))]
fn terminal_routes() -> Router<AppState> {
    Router::new()
}
