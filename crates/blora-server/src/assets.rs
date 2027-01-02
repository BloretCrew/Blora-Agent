// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Embedded web assets and their HTTP responses.

use std::path::{Component, Path};

use axum::extract::Path as AxumPath;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const BLORA_AGENT_JS: &str = include_str!("../../../web/blora-agent.js");
const BLORA_AGENT_WATCH_JS: &str = include_str!("../../../web/blora-agent-watch.js");
const BLORA_AGENT_CSS: &str = include_str!("../../../web/blora-agent.css");
const BLORA_AGENT_WATCH_CSS: &str = include_str!("../../../web/blora-agent-watch.css");
const BLORA_UI_JS: &str = include_str!("../../../web/blora-ui.js");
const BLORA_UI_CHARTS_JS: &str = include_str!("../../../web/blora-ui-charts.js");
const BLORA_UI_CSS: &str = include_str!("../../../web/blora-ui.css");
const BLORA_UI_GLASS_JS: &str = include_str!("../../../web/blora-ui-glass.js");
const LIQUID_OPTICS_JS: &str = include_str!("../../../web/liquid-optics.js");
const LIQUID_SWITCH_JS: &str = include_str!("../../../web/liquid-switch.js");
const BA_RIGHT_PANEL_JS: &str = include_str!("../../../web/ba-right-panel.js");
const BA_SETTINGS_JS: &str = include_str!("../../../web/ba-settings.js");
const BA_SETTINGS_CSS: &str = include_str!("../../../web/ba-settings.css");
const BA_GROUP_JS: &str = include_str!("../../../web/ba-group.js");
const BA_SNOWLUMA_JS: &str = include_str!("../../../web/ba-snowluma.js");
const BA_GROUP_CSS: &str = include_str!("../../../web/ba-group.css");
const BA_PTY_JS: &str = include_str!("../../../web/ba-pty.js");
const BA_BROWSER_JS: &str = include_str!("../../../web/ba-browser.js");
const BA_BROWSER_GEOMETRY_JS: &str = include_str!("../../../web/ba-browser-geometry.js");
const BA_BROWSER_CSS: &str = include_str!("../../../web/ba-browser.css");
const BLORA_LOCAL_ADAPTER_JS: &str = include_str!("../../../web/blora-local-adapter.js");
const DOM_JS: &str = include_str!("../../../web/dom.js");
const I18N_JS: &str = include_str!("../../../web/i18n.js");
const BLORA_DIALOG_JS: &str = include_str!("../../../web/blora-dialog.js");
const BLORA_FOUNDATION_JS: &str = include_str!("../../../web/blora-foundation.js");
const SCHEME_TRANSITION_JS: &str = include_str!("../../../web/scheme-transition.js");
const BLORA_SELECT_ICONS_JS: &str = include_str!("../../../web/blora-select-icons.js");
const THEMES_CSS: &str = include_str!("../../../web/themes.css");
const LIQUID_GLASS_CSS: &str = include_str!("../../../web/liquid-glass.css");
const MODEL_LIBRARY_FILTER_CSS: &str = include_str!("../../../web/model-library-filter.css");
const MODEL_LIBRARY_FILTER_BAR_JS: &str = include_str!("../../../web/model-library-filter-bar.js");
const VENDOR_MARKED_JS: &str = include_str!("../../../web/vendor/marked.min.js");
const VENDOR_FLUENT_ICONS_JS: &str = include_str!("../../../web/vendor/fluent-icons.js");
const VENDOR_FLUENT_ICONS_CSS: &str = include_str!("../../../web/vendor/fluent-icons.css");
const VENDOR_XTERM_JS: &str = include_str!("../../../web/vendor/xterm/xterm.js");
const VENDOR_XTERM_CSS: &str = include_str!("../../../web/vendor/xterm/xterm.css");
const VENDOR_XTERM_ADDON_FIT_JS: &str = include_str!("../../../web/vendor/xterm/addon-fit.js");

pub(super) async fn index(headers: HeaderMap) -> Response {
    static_response(&headers, "text/html; charset=utf-8", INDEX_HTML)
}

pub(super) async fn blora_agent_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_AGENT_JS)
}

pub(super) async fn blora_agent_watch_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_AGENT_WATCH_JS)
}

pub(super) async fn blora_agent_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, BLORA_AGENT_CSS)
}

pub(super) async fn blora_agent_watch_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, BLORA_AGENT_WATCH_CSS)
}

pub(super) async fn blora_ui_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_UI_JS)
}

pub(super) async fn blora_ui_charts_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_UI_CHARTS_JS)
}

pub(super) async fn blora_ui_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, BLORA_UI_CSS)
}

pub(super) async fn blora_ui_glass_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_UI_GLASS_JS)
}

pub(super) async fn liquid_optics_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, LIQUID_OPTICS_JS)
}

pub(super) async fn liquid_switch_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, LIQUID_SWITCH_JS)
}

pub(super) async fn ba_right_panel_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BA_RIGHT_PANEL_JS)
}

pub(super) async fn ba_settings_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BA_SETTINGS_JS)
}

pub(super) async fn ba_settings_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, BA_SETTINGS_CSS)
}

pub(super) async fn ba_snowluma_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BA_SNOWLUMA_JS)
}

pub(super) async fn ba_group_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BA_GROUP_JS)
}

pub(super) async fn ba_group_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, BA_GROUP_CSS)
}

pub(super) async fn ba_pty_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BA_PTY_JS)
}

pub(super) async fn ba_browser_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BA_BROWSER_JS)
}

pub(super) async fn ba_browser_geometry_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BA_BROWSER_GEOMETRY_JS)
}

pub(super) async fn ba_browser_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, BA_BROWSER_CSS)
}

pub(super) async fn blora_local_adapter_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_LOCAL_ADAPTER_JS)
}

pub(super) async fn dom_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, DOM_JS)
}

pub(super) async fn i18n_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, I18N_JS)
}

pub(super) async fn blora_dialog_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_DIALOG_JS)
}

pub(super) async fn blora_foundation_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_FOUNDATION_JS)
}

pub(super) async fn scheme_transition_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, SCHEME_TRANSITION_JS)
}

pub(super) async fn blora_select_icons_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, BLORA_SELECT_ICONS_JS)
}

pub(super) async fn themes_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, THEMES_CSS)
}

pub(super) async fn liquid_glass_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, LIQUID_GLASS_CSS)
}

pub(super) async fn model_library_filter_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, MODEL_LIBRARY_FILTER_CSS)
}

pub(super) async fn model_library_filter_bar_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, MODEL_LIBRARY_FILTER_BAR_JS)
}

pub(super) async fn vendor_marked_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, VENDOR_MARKED_JS)
}

pub(super) async fn vendor_fluent_icons_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, VENDOR_FLUENT_ICONS_JS)
}

pub(super) async fn vendor_fluent_icons_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, VENDOR_FLUENT_ICONS_CSS)
}

pub(super) async fn vendor_xterm_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, VENDOR_XTERM_JS)
}

pub(super) async fn vendor_xterm_css(headers: HeaderMap) -> Response {
    css_with_headers(&headers, VENDOR_XTERM_CSS)
}

pub(super) async fn vendor_xterm_addon_fit_js(headers: HeaderMap) -> Response {
    js_with_headers(&headers, VENDOR_XTERM_ADDON_FIT_JS)
}

pub(super) async fn vendor_asset(headers: HeaderMap, AxumPath(path): AxumPath<String>) -> Response {
    let Some(body) = resolve_vendor(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if path.ends_with(".css") {
        css_with_headers(&headers, body)
    } else {
        js_with_headers(&headers, body)
    }
}

const BRAND_AVATAR_PNG: &[u8] = include_bytes!("../../../web/brand/avatar.png");
const BRAND_ICON_JPG: &[u8] = include_bytes!("../../../ICO.jpg");
const FAVICON_ICO: &[u8] = include_bytes!("../../../web/favicon.ico");

pub(super) async fn favicon(headers: HeaderMap) -> Response {
    bytes_response(&headers, "image/x-icon", FAVICON_ICO)
}

pub(super) async fn brand_avatar(headers: HeaderMap) -> Response {
    bytes_response(&headers, "image/png", BRAND_AVATAR_PNG)
}

pub(super) async fn brand_avatar_jpg(headers: HeaderMap) -> Response {
    bytes_response(&headers, "image/jpeg", BRAND_ICON_JPG)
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

fn asset_etag(body: impl AsRef<[u8]>) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in body.as_ref() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("\"{:x}-{:x}\"", body.as_ref().len(), hash)
}

fn cached_etag(body: &'static str) -> HeaderValue {
    use std::collections::HashMap;
    use std::sync::{OnceLock, RwLock};

    static CACHE: OnceLock<RwLock<HashMap<usize, HeaderValue>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = body.as_ptr() as usize;
    if let Ok(guard) = cache.read()
        && let Some(value) = guard.get(&key)
    {
        return value.clone();
    }
    let etag = asset_etag(body);
    let value = HeaderValue::from_str(&etag).expect("valid hex etag");
    if let Ok(mut guard) = cache.write() {
        guard.insert(key, value.clone());
    }
    value
}

const GZIP_MIN_BYTES: usize = 512;

fn accepts_gzip(request_headers: &HeaderMap) -> bool {
    request_headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',').any(|part| {
                let mut pieces = part.split(';');
                let coding = pieces.next().unwrap_or("").trim();
                let rejected = pieces.any(|param| {
                    param
                        .trim()
                        .strip_prefix("q=")
                        .and_then(|q| q.parse::<f32>().ok())
                        .is_some_and(|q| q <= 0.0)
                });
                coding.eq_ignore_ascii_case("gzip") && !rejected
            })
        })
}

fn gzip_etag(base: &HeaderValue) -> HeaderValue {
    let raw = base.to_str().unwrap_or("\"\"");
    let trimmed = raw.trim_matches('"');
    HeaderValue::from_str(&format!("\"{trimmed}-gzip\"")).unwrap_or_else(|_| base.clone())
}

fn cached_gzip(body: &'static str) -> Vec<u8> {
    use std::collections::HashMap;
    use std::io::Write;
    use std::sync::{Arc, OnceLock, RwLock};

    static CACHE: OnceLock<RwLock<HashMap<usize, Arc<[u8]>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = body.as_ptr() as usize;
    if let Ok(guard) = cache.read()
        && let Some(bytes) = guard.get(&key)
    {
        return bytes.to_vec();
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let compressed: Arc<[u8]> = if encoder.write_all(body.as_bytes()).is_ok() {
        encoder.finish().unwrap_or_default().into()
    } else {
        Arc::from(&[][..])
    };
    if !compressed.is_empty()
        && let Ok(mut guard) = cache.write()
    {
        guard.insert(key, Arc::clone(&compressed));
    }
    compressed.to_vec()
}

fn static_response(
    request_headers: &HeaderMap,
    content_type: &'static str,
    body: &'static str,
) -> Response {
    let base_etag = cached_etag(body);
    let compress = accepts_gzip(request_headers) && body.len() >= GZIP_MIN_BYTES;
    let etag_header = if compress {
        gzip_etag(&base_etag)
    } else {
        base_etag
    };
    let etag = etag_header.to_str().unwrap_or("");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, must-revalidate"),
    );
    headers.insert(header::ETAG, etag_header.clone());
    if compress {
        headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    if request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',')
                .any(|tag| tag.trim() == etag || tag.trim() == "*")
        })
    {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if compress {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        return (headers, cached_gzip(body)).into_response();
    }
    (headers, body).into_response()
}

fn bytes_response(
    request_headers: &HeaderMap,
    content_type: &'static str,
    body: &'static [u8],
) -> Response {
    let etag = asset_etag(body);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, must-revalidate"),
    );
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).expect("valid hex etag"),
    );
    if request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',')
                .any(|tag| tag.trim() == etag || tag.trim() == "*")
        })
    {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    (headers, body).into_response()
}

pub(super) fn css_with_headers(request_headers: &HeaderMap, body: &'static str) -> Response {
    static_response(request_headers, "text/css; charset=utf-8", body)
}

pub(super) fn js_with_headers(request_headers: &HeaderMap, body: &'static str) -> Response {
    static_response(request_headers, "text/javascript; charset=utf-8", body)
}

#[cfg(test)]
mod tests {
    use super::{asset_etag, js_with_headers, resolve_vendor};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

    #[test]
    fn vendor_paths_are_confined_and_supported() {
        assert!(resolve_vendor("../secret.css").is_none());
        assert!(resolve_vendor("components/alert/alert.rs").is_none());
        assert!(resolve_vendor("tokens.css").is_some());
        assert!(resolve_vendor("foundations/reset.css").is_some());
    }

    #[tokio::test]
    async fn brand_icons_serve_matching_bytes_and_content_types() {
        let cases = [
            (super::favicon(HeaderMap::new()).await, "image/x-icon"),
            (super::brand_avatar(HeaderMap::new()).await, "image/png"),
            (
                super::brand_avatar_jpg(HeaderMap::new()).await,
                "image/jpeg",
            ),
        ];
        let mut bodies = Vec::new();
        for (response, expected_type) in cases {
            assert_eq!(
                response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some(expected_type)
            );
            assert!(response.headers().contains_key(header::ETAG));
            bodies.push(
                axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec(),
            );
        }
        assert_eq!(&bodies[0][..4], &[0x00, 0x00, 0x01, 0x00]);
        assert_eq!(
            &bodies[1][..8],
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        );
        assert_eq!(&bodies[2][..3], &[0xff, 0xd8, 0xff]);

        // ETag revalidation still works for binary icons.
        let first = super::favicon(HeaderMap::new()).await;
        let etag = first.headers().get(header::ETAG).unwrap().clone();
        let mut revalidate = HeaderMap::new();
        revalidate.insert(header::IF_NONE_MATCH, etag);
        assert_eq!(
            super::favicon(revalidate).await.status(),
            StatusCode::NOT_MODIFIED
        );
    }

    #[test]
    fn index_loads_the_intelligent_ui_runtime_assets() {
        assert!(super::INDEX_HTML.contains("/blora-ui.css"));
        assert!(super::INDEX_HTML.contains("/scheme-transition.js"));
        assert!(super::SCHEME_TRANSITION_JS.contains("startViewTransition"));
        assert!(super::INDEX_HTML.contains("/blora-ui.js"));
        assert!(super::INDEX_HTML.contains("/blora-ui-charts.js"));
        assert!(super::BLORA_UI_JS.contains("BloraUI"));
        assert!(super::BLORA_UI_CHARTS_JS.contains("BloraUICharts"));
        assert!(super::BLORA_UI_CSS.contains(".bui-ui"));
        assert!(super::INDEX_HTML.contains("/blora-ui-glass.js"));
        assert!(super::INDEX_HTML.contains("/js/liquid-optics.js"));
        assert!(super::INDEX_HTML.contains("/js/liquid-switch.js"));
        assert!(super::LIQUID_OPTICS_JS.contains("feDisplacementMap"));
        assert!(super::LIQUID_SWITCH_JS.contains("crewrouter-liquid-switch"));
        assert!(super::BLORA_UI_GLASS_JS.contains("CrewRouterLiquidOptics"));
        assert!(super::INDEX_HTML.contains("id=\"lg-wallpaper\""));
        assert!(super::LIQUID_GLASS_CSS.contains("--g-tint"));
        assert!(super::BLORA_UI_CSS.contains("backdrop-filter: var(--lens"));

        // Script order: the UI runtime must load before the chat page.
        let ui = super::INDEX_HTML.find("/blora-ui.js").unwrap();
        let agent = super::INDEX_HTML.find("/blora-agent.js").unwrap();
        assert!(ui < agent);
        let glass = super::INDEX_HTML.find("/blora-ui-glass.js").unwrap();
        assert!(glass < agent);
    }

    #[test]
    fn embedded_web_exposes_connect_command_center() {
        assert!(super::INDEX_HTML.contains("data-open-connect"));
        assert!(super::INDEX_HTML.contains("/blora-local-adapter.js"));
        assert!(super::BLORA_AGENT_JS.contains("if (command === 'connect')"));
        assert!(super::BLORA_AGENT_JS.contains("async openConnectCenter("));
        assert!(super::BLORA_AGENT_JS.contains("'/api/connector/pair'"));
        assert!(super::BLORA_AGENT_JS.contains("'/api/connector/status'"));
        assert!(super::BLORA_AGENT_JS.contains("'/api/crewrouter/oauth/device'"));
        assert!(super::BLORA_AGENT_CSS.contains(".ba-connect-center"));
        assert!(super::BLORA_AGENT_JS.contains("const BA_SLASH_SPECS"));
        assert!(super::BLORA_AGENT_JS.contains("syncSlashMenu()"));
        for needle in [
            "/api/sessions",
            "/compact",
            "/fork",
            "/checkpoint",
            "/extensions",
            "/memory",
            "/git/status",
        ] {
            assert!(super::BLORA_AGENT_JS.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn embedded_web_exposes_settings_and_channels_ui() {
        assert!(super::INDEX_HTML.contains("/ba-settings.js"));
        assert!(super::INDEX_HTML.contains("/ba-settings.css"));
        assert!(super::INDEX_HTML.contains("/ba-group.js"));
        assert!(super::INDEX_HTML.contains("/ba-group.css"));
        assert!(super::INDEX_HTML.contains("data-open-channels"));
        assert!(super::INDEX_HTML.contains("data-open-settings"));
        assert!(super::BA_SETTINGS_JS.contains("window.BloraSettings"));
        assert!(super::BA_SETTINGS_JS.contains("✦"));
        assert!(super::BA_SETTINGS_CSS.contains(".ba-settings-shell"));
        assert!(super::BA_GROUP_JS.contains("window.BloraGroup"));
        assert!(super::BA_GROUP_JS.contains("/api/channels/qq/status"));
        assert!(super::BA_GROUP_CSS.contains(".ba-group-page"));
        assert!(super::BLORA_AGENT_JS.contains("command === 'channels'"));
        assert!(super::BLORA_AGENT_JS.contains("command === 'settings'"));
    }

    #[test]
    fn static_assets_support_etag_and_304_not_modified() {
        let body = "console.log('ok');";
        let etag = asset_etag(body);
        let first = js_with_headers(&HeaderMap::new(), body);
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(
            first
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok()),
            Some(etag.as_str())
        );

        let mut req_headers = HeaderMap::new();
        req_headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        let cached = js_with_headers(&req_headers, body);
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    }

    #[test]
    fn index_uses_bundled_design_css_and_deferred_scripts() {
        let html = super::INDEX_HTML;
        assert!(html.contains("href=\"/vendor/blora.bundle.css\""));
        assert!(!html.contains("href=\"/vendor/blora.css\""));
        let scripts: Vec<&str> = html
            .match_indices("<script src=\"")
            .map(|(index, _)| {
                let rest = &html[index..];
                rest.split('>').next().unwrap_or("")
            })
            .collect();
        assert!(scripts.len() >= 20);
        for tag in scripts {
            assert!(
                tag.contains(" defer"),
                "external script should be deferred: {tag}"
            );
        }
    }

    #[tokio::test]
    async fn static_assets_negotiate_gzip_with_distinct_etag() {
        let body = super::BLORA_AGENT_JS;
        let mut req_headers = HeaderMap::new();
        req_headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, br"),
        );
        let response = js_with_headers(&req_headers, body);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("gzip")
        );
        assert_eq!(
            response
                .headers()
                .get(header::VARY)
                .and_then(|value| value.to_str().ok()),
            Some("accept-encoding")
        );
        let gzip_etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        assert!(gzip_etag.ends_with("-gzip\""), "{gzip_etag}");
        let plain_etag = asset_etag(body);
        assert_ne!(gzip_etag, plain_etag);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut decoder = flate2::read::GzDecoder::new(&bytes[..]);
        let mut decoded = String::new();
        use std::io::Read;
        decoder.read_to_string(&mut decoded).unwrap();
        assert_eq!(decoded, body);

        let mut revalidate = HeaderMap::new();
        revalidate.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        revalidate.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&gzip_etag).unwrap(),
        );
        let cached = js_with_headers(&revalidate, body);
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    }
}
