// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Embedded web assets and their HTTP responses.

use std::path::{Component, Path};

use axum::extract::Path as AxumPath;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const APP_JS: &str = include_str!("../../../web/app.js");
const ONBOARDING_JS: &str = include_str!("../../../web/onboarding.js");
const IMAGINE_JS: &str = include_str!("../../../web/imagine.js");
const APP_CSS: &str = include_str!("../../../web/app.css");
const LIQUID_CSS: &str = include_str!("../../../web/liquid.css");
const LIQUID_JS: &str = include_str!("../../../web/liquid.js");
const RIGHT_PANEL_JS: &str = include_str!("../../../web/right-panel.js");
pub(super) const THINKING_ORBS_ENGINE: &str =
    include_str!("../../../web/vendor/thinking-orbs.engine.js");
pub(super) const THINKING_ORBS_HOST: &str = include_str!("../../../web/thinking-orbs-host.js");

pub(super) async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

pub(super) async fn app_js() -> Response {
    js(APP_JS)
}

pub(super) async fn onboarding_js() -> Response {
    js(ONBOARDING_JS)
}

pub(super) async fn imagine_js() -> Response {
    js(IMAGINE_JS)
}

pub(super) async fn app_css() -> Response {
    css(APP_CSS)
}

pub(super) async fn liquid_css() -> Response {
    css(LIQUID_CSS)
}

pub(super) async fn liquid_js() -> Response {
    js(LIQUID_JS)
}

pub(super) async fn right_panel_js() -> Response {
    js(RIGHT_PANEL_JS)
}

pub(super) async fn thinking_orbs_engine() -> Response {
    js(THINKING_ORBS_ENGINE)
}

pub(super) async fn thinking_orbs_host() -> Response {
    js(THINKING_ORBS_HOST)
}

pub(super) async fn vendor_asset(AxumPath(path): AxumPath<String>) -> Response {
    let Some(body) = resolve_vendor(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if path.ends_with(".css") {
        css(body)
    } else {
        js(body)
    }
}

const FAVICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="8" fill="#9f5964"/><text x="16" y="22" text-anchor="middle" font-size="14" font-family="system-ui,sans-serif" fill="#faf7f8">BA</text></svg>"##;

pub(super) async fn favicon() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/svg+xml; charset=utf-8"),
    );
    (headers, FAVICON_SVG).into_response()
}

mod vendor_assets {
    include!(concat!(env!("OUT_DIR"), "/vendor_assets.rs"));
}

pub(super) fn resolve_vendor(request: &str) -> Option<&'static str> {
    let request = request.trim_start_matches('/');
    if request.is_empty() {
        return None;
    }
    let path = Path::new(request);
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::Prefix(_) | Component::RootDir
        )
    }) {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    if !matches!(ext, "css" | "js") {
        return None;
    }
    vendor_assets::VENDOR_ASSETS
        .iter()
        .find_map(|(path, contents)| (*path == request).then_some(*contents))
}

pub(super) fn css(body: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/css; charset=utf-8"),
    );
    (headers, body).into_response()
}

pub(crate) fn js(body: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript; charset=utf-8"),
    );
    (headers, body).into_response()
}

#[cfg(test)]
mod tests {
    use super::resolve_vendor;

    #[test]
    fn vendor_paths_are_confined_and_supported() {
        assert!(resolve_vendor("../secret.css").is_none());
        assert!(resolve_vendor("components/alert/alert.rs").is_none());
        assert!(resolve_vendor("tokens.css").is_some());
        assert!(resolve_vendor("foundations/reset.css").is_some());
    }
}
