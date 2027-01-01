// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Daemon network exposure and access-token settings endpoints.

use super::*;
use crate::auth_policy::{constant_time_eq, cookie_value, daemon_control_authorized};
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use blora_types::daemon_network::{
    DaemonListenScope, DaemonNetworkConfig, daemon_access_token_preview,
    ensure_daemon_access_token, generate_daemon_access_token, load_daemon_network_config,
    network_config_exists, read_daemon_access_token, save_daemon_network_config,
    write_daemon_access_token,
};

pub(crate) const LAN_SESSION_COOKIE: &str = "blora_lan_session";
const LAN_SESSION_LIFETIME_SECS: u64 = 12 * 60 * 60;
const PAIRING_LIFETIME: Duration = Duration::from_secs(5 * 60);
pub(crate) const MAX_AUTH_FAILURES: u32 = 20;
pub(crate) const AUTH_FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// 32 unambiguous symbols divide 256 evenly, avoiding modulo bias.
const PAIRING_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub(crate) struct PairingEntry {
    pub code: String,
    pub expires_at: std::time::Instant,
}

pub(crate) struct LanSessionEntry {
    pub expires_at: std::time::Instant,
    pub peer: Option<std::net::IpAddr>,
}

/// Runtime state for daemon network exposure and bearer authentication.
#[derive(Default)]
pub(crate) struct DaemonNetworkRuntime {
    pub home: Option<PathBuf>,
    pub bind: Option<SocketAddr>,
    pub config: DaemonNetworkConfig,
    pub access_token: Option<String>,
    pub failed_auth: HashMap<std::net::IpAddr, (u32, std::time::Instant)>,
    pub pairing: Option<PairingEntry>,
    pub lan_sessions: HashMap<String, LanSessionEntry>,
}

impl DaemonNetworkRuntime {
    pub(crate) fn bearer_authorized(&self, control_token: Option<&str>, supplied: &str) -> bool {
        let control_ok = control_token.is_some_and(|expected| constant_time_eq(expected, supplied));
        let access_ok = self.config.auth_required
            && self
                .access_token
                .as_deref()
                .is_some_and(|expected| constant_time_eq(expected, supplied));
        control_ok || access_ok
    }

    pub fn prune_expired(&mut self) {
        let now = std::time::Instant::now();
        if self
            .pairing
            .as_ref()
            .is_some_and(|entry| entry.expires_at <= now)
        {
            self.pairing = None;
        }
        self.lan_sessions
            .retain(|_, session| session.expires_at > now);
        self.failed_auth
            .retain(|_, (_, first)| now.duration_since(*first) < AUTH_FAILURE_WINDOW);
    }

    pub(crate) fn session_authorized(&self, session: &str) -> bool {
        !session.is_empty()
            && self
                .lan_sessions
                .get(session)
                .is_some_and(|entry| entry.expires_at > std::time::Instant::now())
    }

    pub fn rate_limited(&self, peer: std::net::IpAddr) -> bool {
        self.config.rate_limit
            && self.failed_auth.get(&peer).is_some_and(|(count, first)| {
                first.elapsed() < AUTH_FAILURE_WINDOW && *count > MAX_AUTH_FAILURES
            })
    }

    pub fn record_failure(&mut self, peer: std::net::IpAddr) -> bool {
        let now = std::time::Instant::now();
        self.failed_auth
            .retain(|_, (_, first)| now.duration_since(*first) < AUTH_FAILURE_WINDOW);
        let entry = self.failed_auth.entry(peer).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.0 > MAX_AUTH_FAILURES
    }
}

pub(crate) fn record_auth_failure(state: &AppState, peer: std::net::IpAddr) -> bool {
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !runtime.config.rate_limit {
        return false;
    }
    runtime.record_failure(peer)
}

pub(crate) fn lan_session_authorized(state: &AppState, headers: &HttpHeaderMap) -> bool {
    let Some(session) = cookie_value(headers, LAN_SESSION_COOKIE) else {
        return false;
    };
    let runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.session_authorized(&session)
}

fn generate_pairing_code() -> String {
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    let bytes: Vec<u8> = a
        .as_bytes()
        .iter()
        .chain(b.as_bytes().iter())
        .copied()
        .collect();
    let raw: String = bytes[..12]
        .iter()
        .map(|byte| PAIRING_ALPHABET[usize::from(*byte) % PAIRING_ALPHABET.len()] as char)
        .collect();
    format!("{}-{}-{}", &raw[..4], &raw[4..8], &raw[8..12])
}

fn normalize_pairing(input: &str) -> String {
    input
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_uppercase())
        .collect()
}

#[derive(Deserialize)]
pub(super) struct NetworkUpdateBody {
    version: u64,
    listen_scope: Option<DaemonListenScope>,
    port: Option<u16>,
    auth_required: Option<bool>,
    rate_limit: Option<bool>,
    #[serde(default)]
    rotate_token: bool,
}

fn same_bind(active: SocketAddr, config: &DaemonNetworkConfig) -> bool {
    match config.listen_scope {
        DaemonListenScope::Loopback => {
            active.ip().is_loopback() && (config.port == 0 || active.port() == config.port)
        }
        DaemonListenScope::Lan => active.ip().is_unspecified() && active.port() == config.port,
    }
}

pub(crate) fn runtime_config_for_start(
    home: Option<&FsPath>,
    bind: SocketAddr,
) -> Result<(DaemonNetworkConfig, Option<String>), String> {
    let Some(home) = home else {
        return Ok((DaemonNetworkConfig::default(), None));
    };
    let exists = network_config_exists(home).map_err(|error| error.to_string())?;
    let config = if exists {
        load_daemon_network_config(home).map_err(|error| error.to_string())?
    } else {
        // No saved settings yet: report the ephemeral loopback mode actually
        // in effect instead of implying a fixed port.
        let mut config = DaemonNetworkConfig::default();
        if bind.ip().is_loopback() {
            config.port = 0;
        }
        config
    };
    let token = read_daemon_access_token(home).map_err(|error| error.to_string())?;
    Ok((config, token))
}

fn network_view(runtime: &DaemonNetworkRuntime) -> Value {
    let config = &runtime.config;
    let restart_required = runtime
        .bind
        .is_some_and(|active| !same_bind(active, config));
    let token = runtime.access_token.as_deref();
    let now = std::time::Instant::now();
    let pairing = runtime
        .pairing
        .as_ref()
        .filter(|entry| entry.expires_at > now)
        .map(|entry| {
            json!({
                "code": entry.code,
                "expires_in": entry.expires_at.saturating_duration_since(now).as_secs(),
            })
        });
    let sessions: Vec<Value> = runtime
        .lan_sessions
        .values()
        .filter(|session| session.expires_at > now)
        .take(32)
        .map(|session| {
            json!({
                "peer": session.peer.map(|peer| peer.to_string()),
                "expires_in": session.expires_at.saturating_duration_since(now).as_secs(),
            })
        })
        .collect();
    let mut failing_ip_count = 0usize;
    let mut recent_failures = 0u32;
    let mut blocked_ips = Vec::new();
    for (ip, (count, first)) in &runtime.failed_auth {
        if now.duration_since(*first) >= AUTH_FAILURE_WINDOW {
            continue;
        }
        failing_ip_count += 1;
        recent_failures = recent_failures.saturating_add(*count);
        if *count > MAX_AUTH_FAILURES {
            blocked_ips.push(ip.to_string());
        }
    }
    json!({
        "version": config.version,
        "listen_scope": config.listen_scope.as_str(),
        "port": config.port,
        "auth_required": config.auth_required,
        "rate_limit": config.rate_limit,
        "token": token,
        "token_preview": token.map(daemon_access_token_preview),
        "active_bind": runtime.bind.map(|bind| bind.to_string()),
        "restart_required": restart_required,
        "lan_urls": config.lan_urls(),
        "login_path": "/lan-login",
        "pairing": pairing,
        "lan_session_count": sessions.len(),
        "lan_sessions": sessions,
        "failing_ip_count": failing_ip_count,
        "recent_failures": recent_failures,
        "blocked_ips": blocked_ips,
    })
}

pub(super) async fn read(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.prune_expired();
    Ok(Json(network_view(&runtime)))
}

pub(super) async fn update(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Json(body): Json<NetworkUpdateBody>,
) -> Result<Json<Value>, ApiError> {
    if !daemon_control_authorized(&state, &headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if body.version != runtime.config.version {
        return Err(ApiError::conflict(
            "network settings changed; reload before saving",
        ));
    }
    let mut config = runtime.config.clone();
    if let Some(scope) = body.listen_scope {
        config.listen_scope = scope;
    }
    if let Some(port) = body.port {
        config.port = port;
    }
    if let Some(auth_required) = body.auth_required {
        config.auth_required = auth_required;
    }
    if let Some(rate_limit) = body.rate_limit {
        config.rate_limit = rate_limit;
    }
    config
        .validate()
        .map_err(|error| ApiError(format!("invalid network settings: {error}")))?;
    config.version = runtime.config.version.saturating_add(1);
    let needs_token = config.auth_required || config.listen_scope.is_lan();
    let mut access_token = runtime.access_token.clone();
    if body.rotate_token {
        let token = generate_daemon_access_token();
        if let Some(home) = runtime.home.as_ref() {
            write_daemon_access_token(home, &token).map_err(|error| {
                ApiError::internal(&format!("cannot persist access token: {error}"))
            })?;
        }
        access_token = Some(token);
    } else if needs_token && access_token.is_none() {
        let token = runtime
            .home
            .as_ref()
            .map(|home| ensure_daemon_access_token(home))
            .transpose()
            .map_err(|error| ApiError::internal(&format!("cannot persist access token: {error}")))?
            .unwrap_or_else(generate_daemon_access_token);
        access_token = Some(token);
    }
    if let Some(home) = runtime.home.as_ref() {
        save_daemon_network_config(home, &config).map_err(|error| {
            ApiError::internal(&format!("cannot persist network settings: {error}"))
        })?;
    }
    let revoke_sessions = body.rotate_token || config.auth_required != runtime.config.auth_required;
    runtime.config = config;
    runtime.access_token = access_token;
    runtime.failed_auth.clear();
    if revoke_sessions {
        runtime.lan_sessions.clear();
        runtime.pairing = None;
    }
    runtime.prune_expired();
    Ok(Json(network_view(&runtime)))
}

fn require_local_control(state: &AppState, headers: &HttpHeaderMap) -> Result<(), ApiError> {
    if !daemon_control_authorized(state, headers) {
        return Err(ApiError::unauthorized());
    }
    if !state.daemon_mode {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

pub(super) async fn create_pairing(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_control(&state, &headers)?;
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !runtime.config.auth_required {
        return Err(ApiError("请先开启访问鉴权后再生成登录配对码".to_owned()));
    }
    runtime.prune_expired();
    runtime.pairing = Some(PairingEntry {
        code: generate_pairing_code(),
        expires_at: std::time::Instant::now() + PAIRING_LIFETIME,
    });
    Ok(Json(network_view(&runtime)))
}

pub(super) async fn revoke_sessions(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_control(&state, &headers)?;
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.lan_sessions.clear();
    runtime.pairing = None;
    Ok(Json(network_view(&runtime)))
}

pub(super) async fn clear_failures(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_local_control(&state, &headers)?;
    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.failed_auth.clear();
    runtime.prune_expired();
    Ok(Json(network_view(&runtime)))
}

// Liquid Glass login page (BloraDesign3 晶液):
// - 玻璃只给控制层外壳；文字和数据坐在 --sheet 纸面上
// - 透镜折射（window 配方，Chromium backdrop-filter url()），非 Chromium 回退轻模糊
// - 无描边、无 rim glow，轮廓来自材质对比与软阴影；同心圆角 28 → 20 → 12
// All assets are inline; CSP pins the inline script by SHA-256 hash.
const LOGIN_SCRIPT: &str = r##"(() => {
  'use strict';
  const root = document.documentElement;
  const storeKey = 'blora-lan-login-theme';
  try {
    const saved = localStorage.getItem(storeKey);
    if (saved === 'light' || saved === 'dark') root.dataset.theme = saved;
  } catch {}
  const reducedMotion = () => matchMedia('(prefers-reduced-motion: reduce)').matches;
  let activeTransition = null;
  let cssFadeTimer = 0;
  function switchTheme() {
    const next = root.dataset.theme === 'dark' ? 'light' : 'dark';
    if (activeTransition) { try { activeTransition.skipTransition(); } catch {} }
    if (!reducedMotion() && typeof document.startViewTransition === 'function') {
      activeTransition = document.startViewTransition(() => {
        root.dataset.theme = next;
        try { localStorage.setItem(storeKey, next); } catch {}
      });
      activeTransition.finished.finally(() => { activeTransition = null; });
      return;
    }
    if (!reducedMotion()) {
      root.classList.add('scheme-fading');
      clearTimeout(cssFadeTimer);
      cssFadeTimer = setTimeout(() => root.classList.remove('scheme-fading'), 420);
    }
    root.dataset.theme = next;
    try { localStorage.setItem(storeKey, next); } catch {}
  }
  const init = () => {
    const toggle = document.getElementById('theme-toggle');
    if (toggle) toggle.addEventListener('click', switchTheme);

    const LENS_OK = /(?:Chrome|Chromium|Edg)\/\d/.test(navigator.userAgent)
      && !/(?:Firefox|CriOS|EdgiOS)\//.test(navigator.userAgent)
      && typeof CSS !== 'undefined' && CSS.supports('backdrop-filter', 'url(#probe)')
      && !matchMedia('(prefers-reduced-transparency: reduce)').matches;
    const card = document.querySelector('.glass-shell');
    const defs = document.getElementById('lg-login-defs');
    if (!LENS_OK || !card || !defs) return;

    const NS = 'http://www.w3.org/2000/svg';
    const LUT_SIZE = 256;
    const expoDivisor = Math.expm1(3);
    const expoLut = new Float32Array(LUT_SIZE + 1);
    for (let i = 0; i <= LUT_SIZE; i++) expoLut[i] = Math.expm1(3 * (i / LUT_SIZE)) / expoDivisor;

    const filter = document.createElementNS(NS, 'filter');
    filter.setAttribute('id', 'lg-login-window-lens');
    for (const [k, v] of Object.entries({
      filterUnits: 'userSpaceOnUse', primitiveUnits: 'userSpaceOnUse',
      'color-interpolation-filters': 'sRGB', x: 0, y: 0
    })) filter.setAttribute(k, v);
    defs.appendChild(filter);

    let lastKey = '', lastUrl = '', raf = 0;
    function buildMap(w, h, r, bezel, res) {
      const mw = w > 240 ? Math.max(4, Math.round(w / 4) * 4) : w;
      const mh = h > 240 ? Math.max(4, Math.round(h / 4) * 4) : h;
      const W = Math.max(2, Math.round(mw * res)), H = Math.max(2, Math.round(mh * res));
      const key = [W, H, Math.round(r), Math.round(bezel * 2)].join('|');
      if (key === lastKey && lastUrl) return { W, H, url: lastUrl };

      const stride = (W * 3 + 3) & ~3;
      const bytes = new Uint8Array(54 + stride * H);
      bytes.fill(128, 54);
      const view = new DataView(bytes.buffer);
      bytes[0] = 66; bytes[1] = 77;
      view.setUint32(2, bytes.length, true);
      view.setUint32(10, 54, true);
      view.setUint32(14, 40, true);
      view.setInt32(18, W, true);
      view.setInt32(22, H, true);
      view.setUint16(26, 1, true);
      view.setUint16(28, 24, true);
      view.setUint32(34, stride * H, true);

      const hw = mw / 2, hh = mh / 2, rr = Math.min(r, hw, hh);
      const invResX = mw / W, invResY = mh / H, invBezel = 1 / bezel;
      const k = Math.max(bezel, rr);
      const xLimit = Math.min(Math.ceil(W / 2), Math.ceil(k / invResX) + 1);
      const yLimit = Math.min(Math.ceil(H / 2), Math.ceil(k / invResY) + 1);
      const halfW = Math.ceil(W / 2), halfH = Math.ceil(H / 2);
      const innerX = hw - rr, innerY = hh - rr;
      for (let y = 0; y < halfH; y++) {
        const qy = hh - (y + .5) * invResY - innerY;
        const rowTop = 54 + (H - 1 - y) * stride, rowBot = 54 + y * stride;
        const rowSpan = y < yLimit ? halfW : xLimit;
        for (let x = 0; x < rowSpan; x++) {
          const qx = hw - (x + .5) * invResX - innerX;
          let dist, nx, ny;
          if (qx > 0 && qy > 0) {
            const len = Math.hypot(qx, qy) || 1;
            dist = rr - len; nx = qx / len; ny = qy / len;
          } else if (qx > qy) {
            dist = rr - qx; nx = 1; ny = 0;
          } else {
            dist = rr - qy; nx = 0; ny = 1;
          }
          const t = 1 - dist * invBezel;
          if (t <= 0) continue;
          const idx = t >= 1 ? LUT_SIZE : (t * LUT_SIZE + .5) | 0;
          const m = expoLut[idx] * 127;
          const dx = (nx * m + .5) | 0, dy = (ny * m + .5) | 0;
          const rL = 128 + dx, rR = 128 - dx, gT = 128 + dy, gB = 128 - dy;
          const xMir = W - 1 - x, oTL = rowTop + x * 3;
          bytes[oTL + 1] = gT; bytes[oTL + 2] = rL;
          if (xMir !== x) { bytes[rowTop + xMir * 3 + 1] = gT; bytes[rowTop + xMir * 3 + 2] = rR; }
          if (y * 2 !== H - 1) {
            const oBL = rowBot + x * 3;
            bytes[oBL + 1] = gB; bytes[oBL + 2] = rL;
            if (xMir !== x) { bytes[rowBot + xMir * 3 + 1] = gB; bytes[rowBot + xMir * 3 + 2] = rR; }
          }
        }
      }
      const url = URL.createObjectURL(new Blob([bytes], { type: 'image/bmp' }));
      if (lastUrl) URL.revokeObjectURL(lastUrl);
      lastKey = key; lastUrl = url;
      return { W, H, url };
    }

    function update() {
      raf = 0;
      const w = card.offsetWidth, h = card.offsetHeight;
      if (!w || !h) return;
      const small = Math.min(w, h), radius = Math.min(28, small / 2);
      const bezel = Math.min(33.6, small / 2), depth = Math.min(32.2, small * .4);
      const res = Math.min(.5, Math.max(.35, Math.min(.5, 480 / w)));
      const map = buildMap(w, h, radius, bezel, res);
      filter.setAttribute('width', w);
      filter.setAttribute('height', h);
      filter.innerHTML = `<feImage href="${map.url}" x="0" y="0" width="${w}" height="${h}" preserveAspectRatio="none" result="map"/>`
        + `<feDisplacementMap in="SourceGraphic" in2="map" scale="${(2 * depth).toFixed(2)}" xChannelSelector="R" yChannelSelector="G" result="disp"/>`
        + `<feGaussianBlur in="disp" stdDeviation="1.20" edgeMode="duplicate"/>`;
      card.style.setProperty('--lens', 'url(#lg-login-window-lens)');
    }
    const schedule = () => { if (!raf) raf = requestAnimationFrame(update); };
    if (typeof ResizeObserver === 'function') new ResizeObserver(schedule).observe(card);
    addEventListener('resize', schedule, { passive: true });
    schedule();
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init, { once: true });
  else init();
})();
"##;

const LOGIN_HTML_TEMPLATE: &str = r##"<!doctype html>
<html lang="zh-CN" data-theme="dark" data-palette="ice"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="dark light">
<link rel="icon" href="/favicon.ico" sizes="any" type="image/x-icon">
<link rel="icon" href="/brand/avatar.png" type="image/png">
<link rel="apple-touch-icon" href="/brand/avatar.png">
<title>Blora Agent · 局域网访问登录</title>
<style>
:root, :root[data-theme="dark"] {
  --hue: 258; --chroma: .13;
  --font-sans: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Helvetica Neue", "Segoe UI", sans-serif;
  --font-display: -apple-system, BlinkMacSystemFont, "SF Pro Display", "PingFang SC", "Helvetica Neue", sans-serif;
  --spring: cubic-bezier(.3, 1.45, .55, 1);
  --ease-out: cubic-bezier(.2, .8, .2, 1);
  --accent: oklch(.62 calc(var(--chroma) * 1.35) var(--hue));
  --accent-hi: oklch(.72 calc(var(--chroma) * 1.3) calc(var(--hue) - 12));
  --accent-soft: oklch(.72 calc(var(--chroma) * 1.2) var(--hue) / .18);
  --on-accent: #fff;
  --text: oklch(.97 .004 var(--hue));
  --text-2: oklch(.97 .004 var(--hue) / .66);
  --text-3: oklch(.97 .004 var(--hue) / .44);
  --line: oklch(1 0 0 / .08);
  --danger: oklch(.78 .15 25);
  --danger-soft: oklch(.7 .16 25 / .18);
  --g-tint: oklch(.2 .015 var(--hue) / .42);
  --g-depth: inset 0 1px 1px oklch(1 0 0 / .12), 0 0 0 .5px oklch(0 0 0 / .3);
  --g-fallback: blur(18px);
  --g-field-glass: oklch(.3 .014 var(--hue) / .5);
  --g-field-glass-hover: oklch(.34 .016 var(--hue) / .58);
  --g-field-glass-focus: oklch(.185 .012 var(--hue) / .82);
  --sheet: oklch(.185 .012 var(--hue));
  --shadow-win-focus: 0 46px 96px -24px oklch(0 0 0 / .72), 0 18px 36px -14px oklch(0 0 0 / .5);
  --shadow-control: inset 0 0 0 .5px oklch(1 0 0 / .13);
  --focus-ring: 0 0 0 3.5px oklch(.8 .13 var(--hue) / .3);
  --wp-bg: oklch(.273 calc(var(--chroma) * .19) calc(var(--hue) + 10));
  --wp-1: oklch(.34 calc(var(--chroma) * .24) calc(var(--hue) + 18));
  --wp-2: oklch(.397 calc(var(--chroma) * .33) calc(var(--hue) + 11));
  --wp-3: oklch(.446 calc(var(--chroma) * .38) calc(var(--hue) + 9));
  --wp-4: oklch(.485 calc(var(--chroma) * .4) calc(var(--hue) + 12));
  --wp-5: oklch(.405 calc(var(--chroma) * .33) calc(var(--hue) + 11));
  --wp-6: oklch(.343 calc(var(--chroma) * .25) calc(var(--hue) + 10));
  color-scheme: dark;
}
:root[data-theme="light"] {
  --accent: oklch(.58 calc(var(--chroma) * 1.3) var(--hue));
  --accent-hi: oklch(.68 calc(var(--chroma) * 1.25) calc(var(--hue) - 12));
  --accent-soft: oklch(.6 calc(var(--chroma) * 1.2) var(--hue) / .13);
  --on-accent: #fff;
  --text: oklch(.2 .02 var(--hue));
  --text-2: oklch(.2 .02 var(--hue) / .64);
  --text-3: oklch(.2 .02 var(--hue) / .44);
  --line: oklch(.2 .03 var(--hue) / .075);
  --danger: oklch(.56 .19 25);
  --danger-soft: oklch(.6 .19 25 / .12);
  --g-tint: oklch(.99 .006 var(--hue) / .3);
  --g-depth: inset 0 1px 1px oklch(1 0 0 / .55), inset 0 0 0 .5px oklch(1 0 0 / .3);
  --g-fallback: blur(16px);
  --g-field-glass: oklch(.94 .008 var(--hue) / .55);
  --g-field-glass-hover: oklch(.92 .01 var(--hue) / .65);
  --g-field-glass-focus: oklch(.996 .002 var(--hue) / .82);
  --sheet: oklch(.996 .002 var(--hue));
  --shadow-win-focus: 0 46px 90px -26px oklch(.26 .08 var(--hue) / .5), 0 18px 34px -16px oklch(.26 .07 var(--hue) / .3);
  --shadow-control: inset 0 0 0 .5px oklch(.2 .03 var(--hue) / .13);
  --focus-ring: 0 0 0 3.5px oklch(.6 .17 var(--hue) / .22);
  --wp-bg: oklch(.918 calc(var(--chroma) * .18) calc(var(--hue) + 4));
  --wp-1: oklch(.861 calc(var(--chroma) * .31) calc(var(--hue) + 5));
  --wp-2: oklch(.781 calc(var(--chroma) * .53) calc(var(--hue) + 4));
  --wp-3: oklch(.646 calc(var(--chroma) * .72) calc(var(--hue) + 6));
  --wp-4: oklch(.509 calc(var(--chroma) * .85) calc(var(--hue) + 10));
  --wp-5: oklch(.836 calc(var(--chroma) * .29) calc(var(--hue) - 3));
  --wp-6: oklch(.876 calc(var(--chroma) * .14) calc(var(--hue) - 43));
  color-scheme: light;
}
*, *::before, *::after { box-sizing: border-box; }
html, body { margin: 0; min-height: 100%; }
::view-transition-group(root) { animation: none; }
::view-transition-old(root) { animation: none; opacity: 1; mix-blend-mode: normal; }
::view-transition-new(root) { animation: scheme-fade-in 360ms cubic-bezier(.2, 0, 0, 1) both; mix-blend-mode: normal; }
@keyframes scheme-fade-in { from { opacity: 0; } to { opacity: 1; } }
html.scheme-fading body,
html.scheme-fading .paper,
html.scheme-fading .lg-wallpaper,
html.scheme-fading .glass-shell,
html.scheme-fading .theme-btn,
html.scheme-fading .field-label,
html.scheme-fading .lead,
html.scheme-fading .field-hint,
html.scheme-fading .footnote {
  transition: background-color .36s cubic-bezier(.2, 0, 0, 1), color .36s cubic-bezier(.2, 0, 0, 1), border-color .36s cubic-bezier(.2, 0, 0, 1), box-shadow .36s cubic-bezier(.2, 0, 0, 1);
}
html.scheme-fading .lg-wallpaper svg rect,
html.scheme-fading .lg-wallpaper svg path {
  transition: fill .36s cubic-bezier(.2, 0, 0, 1);
}
body {
  min-height: 100dvh;
  font-family: var(--font-sans);
  color: var(--text);
  background: var(--wp-bg);
  -webkit-font-smoothing: antialiased;
  text-rendering: optimizeLegibility;
}
.lg-wallpaper { position: fixed; inset: 0; z-index: 0; pointer-events: none; background: var(--wp-bg); }
.lg-wallpaper svg { display: block; width: 100%; height: 100%; }
.stage { position: relative; z-index: 1; min-height: 100dvh; display: grid; place-items: center; padding: 24px 16px; }
.glass-shell {
  isolation: isolate;
  width: min(100%, 436px);
  padding: 10px;
  border: 0;
  border-radius: 28px;
  background: var(--g-tint);
  box-shadow: var(--g-depth), var(--shadow-win-focus);
  -webkit-backdrop-filter: var(--g-fallback);
  backdrop-filter: var(--lens, var(--g-fallback));
  animation: card-in .45s var(--ease-out) both;
}
@keyframes card-in { from { opacity: 0; transform: translateY(10px) scale(.985); } to { opacity: 1; transform: none; } }
.paper { background: var(--sheet); border-radius: 20px; padding: 24px 22px 20px; }
.brand-row { display: flex; align-items: center; gap: 12px; margin-bottom: 22px; }
.brand-icon {
  width: 42px; height: 42px; flex: none; display: grid; place-items: center;
  border-radius: 13px;
  background: linear-gradient(145deg, var(--accent-hi), var(--accent));
  color: var(--on-accent);
  box-shadow: 0 8px 18px -8px var(--accent), inset 0 1px 1px oklch(1 0 0 / .32);
}
.brand-text { flex: 1; min-width: 0; display: grid; gap: 2px; }
.brand-name { font-family: var(--font-display); font-size: 15px; font-weight: 650; letter-spacing: -.01em; }
.brand-sub { font-size: 12px; color: var(--text-3); }
.theme-btn {
  appearance: none; border: 0; cursor: pointer; flex: none;
  width: 34px; height: 34px; border-radius: 999px;
  display: grid; place-items: center;
  background: var(--g-field-glass); color: var(--text-2);
  box-shadow: var(--shadow-control);
  transition: background .2s var(--ease-out), color .2s var(--ease-out), scale .3s var(--spring);
}
.theme-btn:hover { background: var(--g-field-glass-hover); color: var(--text); }
.theme-btn:active { scale: .92; }
.theme-btn:focus-visible { outline: none; box-shadow: var(--shadow-control), var(--focus-ring); }
.icon-sun { display: none; }
:root[data-theme="light"] .icon-sun { display: block; }
:root[data-theme="light"] .icon-moon { display: none; }
h1 { margin: 0 0 8px; font-family: var(--font-display); font-size: 24px; font-weight: 700; letter-spacing: -.02em; line-height: 1.25; }
.lead { margin: 0 0 20px; font-size: 13.5px; line-height: 1.65; color: var(--text-2); }
.banner {
  display: flex; align-items: flex-start; gap: 9px;
  margin: 0 0 18px; padding: 11px 13px;
  border-radius: 12px; background: var(--danger-soft); color: var(--danger);
  font-size: 13px; line-height: 1.5;
}
.banner svg { flex: none; margin-top: 2px; }
.field-label { display: block; margin: 0 0 9px; font-size: 13px; font-weight: 550; color: var(--text-2); }
.code-input {
  appearance: none; display: block; width: 100%; height: 46px;
  padding: 0 18px; border: 0; border-radius: 999px;
  background: var(--g-field-glass); color: var(--text);
  font-family: var(--font-sans); font-size: 15px; font-weight: 500; letter-spacing: .04em;
  transition: background .2s var(--ease-out), box-shadow .2s var(--ease-out);
}
.code-input::placeholder { color: var(--text-3); letter-spacing: .02em; font-weight: 400; }
.code-input:hover { background: var(--g-field-glass-hover); }
.code-input:focus { outline: none; background: var(--g-field-glass-focus); box-shadow: var(--shadow-control), var(--focus-ring); }
.field-hint { margin: 9px 2px 20px; font-size: 12px; line-height: 1.55; color: var(--text-3); }
.submit-btn {
  appearance: none; border: 0; cursor: pointer;
  width: 100%; height: 45px; padding: 0 18px;
  display: inline-flex; align-items: center; justify-content: center; gap: 8px;
  border-radius: 999px; background: var(--accent); color: var(--on-accent);
  font-family: var(--font-sans); font-size: 14.5px; font-weight: 600; letter-spacing: .01em;
  transition: filter .15s, scale .32s var(--spring), box-shadow .2s;
}
.submit-btn:hover { filter: brightness(1.06) saturate(1.05); }
.submit-btn:active { scale: .975; }
.submit-btn:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.divider { height: 1px; background: var(--line); margin: 20px 0 14px; }
.footnote { display: flex; align-items: flex-start; gap: 8px; margin: 0; font-size: 12px; line-height: 1.6; color: var(--text-3); }
.footnote svg { flex: none; margin-top: 3px; opacity: .85; }
.lg-defs { position: fixed; width: 0; height: 0; pointer-events: none; }
@media (max-width: 480px) {
  .glass-shell { padding: 8px; }
  .paper { padding: 20px 18px 18px; border-radius: 22px; }
  h1 { font-size: 22px; }
}
@media (prefers-reduced-motion: reduce) {
  .glass-shell { animation: none; }
  .submit-btn, .theme-btn { transition: none; }
  ::view-transition-old(root), ::view-transition-new(root) { animation: none !important; transition: none !important; }
}
@media (prefers-reduced-transparency: reduce) {
  .glass-shell { backdrop-filter: none !important; background: var(--sheet); }
}
</style>
<script>__LOGIN_SCRIPT__</script>
</head><body>
<div class="lg-wallpaper" aria-hidden="true"><svg viewBox="0 0 1800 1200" preserveAspectRatio="xMidYMid slice">
<rect width="1800" height="1200" style="fill:var(--wp-bg)"/>
<path d="M-180-100H1120C997 91 844 230 613 332L-180 686Z" style="fill:var(--wp-1)"/>
<path d="M-160 1200V884L514 545C835 384 1021 191 1120-100H1287C1207 255 1008 475 666 664L-160 1121Z" style="fill:var(--wp-2)"/>
<path d="M-160 1200V1121L666 664C998 480 1203 260 1287-100H1370C1310 272 1112 537 765 743L-20 1200Z" style="fill:var(--wp-3)"/>
<path d="M-160 1200H-20L765 743C1061 567 1246 347 1332 68C1283 398 1080 666 790 850L237 1200Z" style="fill:var(--wp-4)"/>
<path d="M237 1200 790 850C983 727 1138 566 1236 374C1170 601 1012 792 817 926L419 1200Z" style="fill:var(--wp-5)"/>
<path d="M1800 1200H885C1027 1098 1168 992 1311 909C1477 813 1644 774 1800 779Z" style="fill:var(--wp-6)"/>
</svg></div>
<svg class="lg-defs" aria-hidden="true" focusable="false"><defs id="lg-login-defs"></defs></svg>
<main class="stage">
<section class="glass-shell" aria-labelledby="login-title">
<div class="paper">
<div class="brand-row">
<span class="brand-icon" aria-hidden="true"><svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2.7C12 2.7 5.5 10 5.5 14.5a6.5 6.5 0 0 0 13 0C18.5 10 12 2.7 12 2.7Z"/><path d="M9 14.8a3.2 3.2 0 0 0 3 2.7"/></svg></span>
<div class="brand-text"><span class="brand-name">Blora Agent</span><span class="brand-sub">局域网 · 安全访问</span></div>
<button type="button" class="theme-btn" id="theme-toggle" aria-label="切换深浅色外观" title="切换深浅色外观">
<svg class="icon-moon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M20.5 14.5A8.5 8.5 0 0 1 9.5 3.5a8.5 8.5 0 1 0 11 11Z"/></svg>
<svg class="icon-sun" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4"/></svg>
</button>
</div>
<h1 id="login-title">Blora Agent 局域网登录</h1>
<p class="lead">本机正在以令牌鉴权模式提供局域网服务。请在下方输入本机 TUI「设置 → 网络」生成的一次性登录配对码，或访问令牌（bld_…）。</p>
__BANNER__
<form method="post" action="/api/lan-login" autocomplete="off">
<label class="field-label" for="code">登录配对码或访问令牌</label>
<input class="code-input" id="code" name="code" type="password" placeholder="ABCD-EFGH-JKLM 或 bld_…" required autofocus maxlength="256" autocapitalize="characters" spellcheck="false">
<p class="field-hint">配对码 5 分钟内有效、仅可使用一次；配对码或访问令牌均可直接粘贴。</p>
<button class="submit-btn" type="submit"><span>登录并进入 Blora</span><svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5 12h14M13 6l6 6-6 6"/></svg></button>
</form>
<div class="divider"></div>
<p class="footnote"><svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="4" y="10" width="16" height="11" rx="2.5"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/></svg><span>会话使用 HttpOnly Cookie 保存，12 小时后过期。本机用户可随时在「设置 → 网络」撤销全部局域网会话。</span></p>
</div>
</section>
</main>
</body></html>"##;

fn login_html(error: Option<&str>, retry_after: Option<u64>) -> String {
    let icon = r#"<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5M12 16.5h.01"/></svg>"#;
    let message = match error {
        Some("invalid") => "配对码无效、已过期或已被使用，请核对后重试。".to_owned(),
        Some("auth") => "该 daemon 当前未开启访问令牌鉴权，局域网登录不可用。".to_owned(),
        Some("rate") => format!(
            "失败次数过多，请稍后重试{}。",
            retry_after
                .map(|secs| format!("（约 {secs} 秒后）"))
                .unwrap_or_default()
        ),
        _ => String::new(),
    };
    let banner = if message.is_empty() {
        String::new()
    } else {
        format!("<div class=\"banner\" role=\"alert\">{icon}<span>{message}</span></div>")
    };
    LOGIN_HTML_TEMPLATE
        .replace("__LOGIN_SCRIPT__", LOGIN_SCRIPT)
        .replace("__BANNER__", &banner)
}

fn login_csp() -> &'static str {
    static CSP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CSP.get_or_init(|| {
        use base64::Engine;
        let digest = sha2::Sha256::digest(LOGIN_SCRIPT.as_bytes());
        let hash = base64::engine::general_purpose::STANDARD.encode(digest);
        format!(
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'sha256-{hash}'; img-src blob: data:; form-action 'self'; base-uri 'none'"
        )
    })
}

fn html_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(login_csp()),
            ),
        ],
        Html(html),
    )
        .into_response()
}

pub(super) async fn login_page(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !state.daemon_mode {
        return StatusCode::NOT_FOUND.into_response();
    }
    if lan_session_authorized(&state, &headers) || crate::desktop_auth::authorized(&state, &headers)
    {
        return Redirect::temporary("/").into_response();
    }
    let error = query.get("error").map(String::as_str);
    html_response(StatusCode::OK, login_html(error, None))
}

fn extract_login_code(content_type: &str, bytes: &[u8]) -> String {
    if content_type.starts_with("application/json") {
        serde_json::from_slice::<Value>(bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("code")
                    .or_else(|| value.get("token"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    } else {
        url::form_urlencoded::parse(bytes)
            .find_map(|(key, value)| (key == "code" || key == "token").then(|| value.into_owned()))
            .unwrap_or_default()
    }
}

pub(super) async fn login(
    State(state): State<AppState>,
    request: axum::http::Request<axum::body::Body>,
) -> Response {
    if !state.daemon_mode {
        return StatusCode::NOT_FOUND.into_response();
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = match axum::body::to_bytes(request.into_body(), 16 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return html_response(StatusCode::BAD_REQUEST, login_html(Some("invalid"), None)),
    };
    let candidate = extract_login_code(&content_type, &body);
    let candidate = candidate.trim();

    let mut runtime = state
        .network
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    runtime.prune_expired();
    if let Some(peer_ip) = peer
        && runtime.rate_limited(peer_ip)
    {
        return html_response(
            StatusCode::TOO_MANY_REQUESTS,
            login_html(Some("rate"), Some(60)),
        );
    }
    if !runtime.config.auth_required {
        return html_response(StatusCode::FORBIDDEN, login_html(Some("auth"), None));
    }
    let token_ok = runtime
        .access_token
        .as_deref()
        .is_some_and(|expected| !candidate.is_empty() && constant_time_eq(expected, candidate));
    let pairing_ok = !token_ok
        && !candidate.is_empty()
        && runtime.pairing.as_ref().is_some_and(|entry| {
            constant_time_eq(
                &normalize_pairing(&entry.code),
                &normalize_pairing(candidate),
            )
        });
    if token_ok || pairing_ok {
        if pairing_ok {
            runtime.pairing = None;
        }
        let session = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        runtime.lan_sessions.insert(
            session.clone(),
            LanSessionEntry {
                expires_at: std::time::Instant::now()
                    + Duration::from_secs(LAN_SESSION_LIFETIME_SECS),
                peer,
            },
        );
        if let Some(peer_ip) = peer {
            runtime.failed_auth.remove(&peer_ip);
        }
        let cookie = format!(
            "{LAN_SESSION_COOKIE}={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={LAN_SESSION_LIFETIME_SECS}"
        );
        let mut response = Redirect::to("/").into_response();
        *response.status_mut() = StatusCode::SEE_OTHER;
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("session id is hex"),
        );
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    let limited = peer.is_some_and(|peer_ip| runtime.record_failure(peer_ip));
    let status = if limited {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::UNAUTHORIZED
    };
    html_response(
        status,
        login_html(
            Some(if limited { "rate" } else { "invalid" }),
            limited.then_some(60),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderName, HeaderValue};
    use std::path::Path;

    fn headers(token: &str) -> HttpHeaderMap {
        HttpHeaderMap::from_iter([(
            HeaderName::from_static("x-blora-daemon-control"),
            HeaderValue::from_str(token).unwrap(),
        )])
    }

    #[test]
    fn lan_login_html_uses_liquid_material_and_pinned_script_csp() {
        let html = login_html(Some("invalid"), None);
        assert!(html.contains("class=\"glass-shell\""));
        assert!(html.contains("border-radius: 28px"));
        assert!(html.contains("backdrop-filter: var(--lens, var(--g-fallback))"));
        assert!(html.contains("配对码无效、已过期或已被使用"));
        assert!(html.contains("/api/lan-login"));
        assert!(html.contains(LOGIN_SCRIPT));
        assert!(LOGIN_SCRIPT.contains("startViewTransition"));
        assert!(html.contains("@keyframes scheme-fade-in"));
        assert!(html.contains("html.scheme-fading .lg-wallpaper svg path"));
        assert!(!html.contains("__BANNER__"));
        assert!(!html.contains("__LOGIN_SCRIPT__"));
        let csp = login_csp();
        assert!(csp.contains("script-src 'sha256-"));
        assert!(csp.contains("img-src blob: data:"));
        assert!(!csp.contains("'unsafe-eval'"));
    }

    fn state(home: &Path, bind: SocketAddr) -> AppState {
        let runtime = Arc::new(blora_runtime::Runtime::from_store(
            Arc::new(blora_storage::SqliteStore::open_in_memory().unwrap()),
            blora_runtime::RuntimeConfig::legacy(),
        ));
        AppState {
            runtime,
            workspace: home.to_path_buf(),
            cancels: Arc::default(),
            require_auth: false,
            passport: None,
            device_attempts: Arc::default(),
            passport_sessions: Arc::default(),
            clients: Arc::default(),
            run_admission: Arc::default(),
            shutdown: None,
            control_token: Some("control".into()),
            daemon_mode: true,
            desktop_tickets: Arc::default(),
            desktop_sessions: Arc::default(),
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance_file: None,
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Arc::new(Mutex::new(DaemonNetworkRuntime {
                home: Some(home.to_path_buf()),
                bind: Some(bind),
                config: DaemonNetworkConfig::default(),
                access_token: None,
                failed_auth: HashMap::new(),
                pairing: None,
                lan_sessions: HashMap::new(),
            })),
        }
    }

    fn body(value: Value) -> Json<NetworkUpdateBody> {
        Json(serde_json::from_value(value).unwrap())
    }

    #[test]
    fn same_bind_treats_zero_port_as_current_ephemeral_loopback() {
        let mut config = DaemonNetworkConfig::default();
        config.port = 0;
        assert!(same_bind("127.0.0.1:43210".parse().unwrap(), &config));
        assert!(!same_bind("0.0.0.0:43210".parse().unwrap(), &config));
        config.port = 8787;
        assert!(same_bind("127.0.0.1:8787".parse().unwrap(), &config));
        assert!(!same_bind("127.0.0.1:9000".parse().unwrap(), &config));
        config.listen_scope = DaemonListenScope::Lan;
        assert!(same_bind("0.0.0.0:8787".parse().unwrap(), &config));
        assert!(!same_bind("127.0.0.1:8787".parse().unwrap(), &config));
    }

    #[test]
    fn runtime_bearer_accepts_control_or_access_token_only() {
        let runtime = DaemonNetworkRuntime {
            access_token: Some("bld_access".to_owned()),
            ..Default::default()
        };
        assert!(runtime.bearer_authorized(Some("control"), "control"));
        assert!(runtime.bearer_authorized(Some("control"), "bld_access"));
        assert!(!runtime.bearer_authorized(Some("control"), "wrong"));
        assert!(!runtime.bearer_authorized(Some("control"), ""));
        let disabled = DaemonNetworkRuntime {
            config: DaemonNetworkConfig {
                auth_required: false,
                ..Default::default()
            },
            access_token: Some("bld_access".to_owned()),
            ..Default::default()
        };
        assert!(!disabled.bearer_authorized(Some("control"), "bld_access"));
        assert!(disabled.bearer_authorized(Some("control"), "control"));
    }

    #[test]
    fn runtime_config_without_file_reports_ephemeral_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let (config, token) =
            runtime_config_for_start(Some(dir.path()), "127.0.0.1:43210".parse().unwrap()).unwrap();
        assert_eq!(config.version, 0);
        assert_eq!(config.listen_scope, DaemonListenScope::Loopback);
        assert_eq!(config.port, 0);
        assert!(token.is_none());
    }

    #[tokio::test]
    async fn network_settings_require_control_auth_and_validate_updates() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        assert!(
            read(State(state.clone()), headers("wrong"))
                .await
                .unwrap_err()
                .0
                .contains("unauthorized")
        );
        let initial = read(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        assert_eq!(initial["version"], 0);
        assert_eq!(initial["listen_scope"], "loopback");
        assert_eq!(initial["port"], 8787);
        assert_eq!(initial["token"], serde_json::Value::Null);
        assert_eq!(initial["restart_required"], false);

        let invalid = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 8787,
                "auth_required": false, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(invalid.0.contains("鉴权"));
        let no_port = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 0,
                "auth_required": true, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(no_port.0.contains("端口"));

        let updated = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "lan", "port": 9000,
                "auth_required": true, "rate_limit": false, "rotate_token": false
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(updated["version"], 1);
        assert_eq!(updated["listen_scope"], "lan");
        assert_eq!(updated["port"], 9000);
        assert_eq!(updated["rate_limit"], false);
        assert_eq!(updated["restart_required"], true);
        let token = updated["token"].as_str().unwrap().to_owned();
        assert!(token.starts_with("bld_"));
        assert_ne!(updated["token_preview"], token);
        assert_eq!(load_daemon_network_config(dir.path()).unwrap().version, 1);
        assert_eq!(
            read_daemon_access_token(dir.path()).unwrap().as_deref(),
            Some(token.as_str())
        );

        let conflict = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 0, "listen_scope": "loopback", "port": 8787,
                "auth_required": true, "rate_limit": true
            })),
        )
        .await
        .unwrap_err();
        assert!(conflict.0.starts_with("conflict:"));

        let rotated = update(
            State(state.clone()),
            headers("control"),
            body(json!({
                "version": 1, "listen_scope": "lan", "port": 9000,
                "auth_required": true, "rate_limit": false, "rotate_token": true
            })),
        )
        .await
        .unwrap()
        .0;
        let new_token = rotated["token"].as_str().unwrap().to_owned();
        assert_ne!(new_token, token);
        let network = state
            .network
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!network.bearer_authorized(Some("control"), &token));
        assert!(network.bearer_authorized(Some("control"), &new_token));
        assert!(network.bearer_authorized(Some("control"), "control"));
    }

    #[tokio::test]
    async fn network_control_endpoint_is_local_daemon_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        state.daemon_mode = false;
        assert!(read(State(state), headers("control")).await.is_err());
    }

    #[tokio::test]
    async fn access_token_authorizes_api_and_rate_limits_failures() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path(), "127.0.0.1:8787".parse().unwrap());
        {
            let mut network = state
                .network
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            network.access_token = Some("bld_test_token".to_owned());
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = crate::app_routes::build(state.clone(), None, None);
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let request = |path: &'static str, bearer: Option<&'static str>| {
            tokio::task::spawn_blocking(move || {
                let mut request = ureq::get(&format!("http://{addr}{path}"));
                if let Some(token) = bearer {
                    request = request.set("Authorization", &format!("Bearer {token}"));
                }
                match request.call() {
                    Ok(response) => response.status(),
                    Err(ureq::Error::Status(status, _)) => status,
                    Err(error) => panic!("request failed: {error}"),
                }
            })
        };
        assert_eq!(request("/api/tui/preferences", None).await.unwrap(), 401);
        assert_eq!(
            request("/api/tui/preferences", Some("control"))
                .await
                .unwrap(),
            200
        );
        assert_eq!(
            request("/api/tui/preferences", Some("bld_test_token"))
                .await
                .unwrap(),
            200
        );
        for _ in 0..20 {
            assert_eq!(
                request("/api/tui/preferences", Some("wrong"))
                    .await
                    .unwrap(),
                401
            );
        }
        assert_eq!(
            request("/api/tui/preferences", Some("wrong"))
                .await
                .unwrap(),
            429
        );
        server.abort();
    }

    #[test]
    fn pairing_codes_are_grouped_and_normalized() {
        let code = generate_pairing_code();
        assert_eq!(code.len(), 14);
        assert_eq!(code.matches('-').count(), 2);
        let compact = code.replace('-', "");
        assert_eq!(compact.len(), 12);
        assert_eq!(normalize_pairing(&compact.to_lowercase()), compact);
    }

    #[tokio::test]
    async fn lan_browser_pairing_login_cookie_sessions_and_controls() {
        use axum::{body::Body, extract::ConnectInfo, http::Request};
        use tower::ServiceExt;

        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path(), "0.0.0.0:8787".parse().unwrap());
        {
            let mut network = state
                .network
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            network.access_token = Some("bld_lan_test_token".to_owned());
            network.config.listen_scope = DaemonListenScope::Lan;
            network.config.auth_required = true;
            network.config.rate_limit = true;
        }
        state.daemon_mode = true;

        let call = |req: Request<Body>| {
            let router = crate::app(state.clone());
            async move { router.oneshot(req).await.unwrap() }
        };
        let remote_peer = |port: u16| format!("192.0.2.50:{port}").parse::<SocketAddr>().unwrap();

        // Unauthenticated remote browser navigation to `/` redirects to login.
        let response = call(
            Request::builder()
                .uri("/")
                .header("host", "192.0.2.50:8787")
                .header("accept", "text/html")
                .extension(ConnectInfo(remote_peer(5000)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(response.headers()[header::LOCATION], "/lan-login");

        let response = call(
            Request::builder()
                .uri("/lan-login")
                .header("host", "192.0.2.50:8787")
                .extension(ConnectInfo(remote_peer(5000)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&html).contains("/api/lan-login"));

        // Pairing endpoint requires the local control token.
        assert!(
            create_pairing(State(state.clone()), headers("bad"))
                .await
                .is_err()
        );

        // Cross-origin form submission is rejected by Origin verification.
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://evil.example")
                .header("content-type", "application/x-www-form-urlencoded")
                .extension(ConnectInfo(remote_peer(5001)))
                .body(Body::from("code=x"))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // Issue a pairing code via the control endpoint.
        let view = create_pairing(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        let code = view["pairing"]["code"].as_str().unwrap().to_owned();
        assert!(view["pairing"]["expires_in"].as_u64().unwrap() <= 300);

        // Exchange a lowercase / dashless pairing code for an HttpOnly session cookie.
        let form = format!("code={}", code.replace('-', "").to_lowercase());
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/x-www-form-urlencoded")
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::from(form))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], "/");
        let set_cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        let cookie_pair = set_cookie.split(';').next().unwrap().to_owned();

        // Session cookie authorizes `/` and `/api/*` without a bearer token.
        let response = call(
            Request::builder()
                .uri("/api/tui/preferences")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair)
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = call(
            Request::builder()
                .uri("/")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair)
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        // The pairing code is single-use.
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(remote_peer(5003)))
                .body(Body::from(json!({"code": code}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // Full access token can also log in a browser via JSON.
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(remote_peer(5004)))
                .body(Body::from(
                    json!({"code": "bld_lan_test_token"}).to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);

        // Rotate token revokes active LAN sessions and clears pairings.
        let version = read(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0["version"]
            .as_u64()
            .unwrap();
        let rotated = update(
            State(state.clone()),
            headers("control"),
            body(json!({"version": version, "rotate_token": true})),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(rotated["lan_session_count"], 0);
        assert_eq!(rotated["pairing"], Value::Null);
        let response = call(
            Request::builder()
                .uri("/api/tui/preferences")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair)
                .extension(ConnectInfo(remote_peer(5002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // Brute-force attempts from a single IP get rate limited, then clearable.
        let peer = ConnectInfo("192.0.2.99:6000".parse::<SocketAddr>().unwrap());
        for attempt in 1..=20 {
            let response = call(
                Request::builder()
                    .method("POST")
                    .uri("/api/lan-login")
                    .header("host", "192.0.2.50:8787")
                    .header("origin", "http://192.0.2.50:8787")
                    .header("content-type", "application/json")
                    .extension(peer)
                    .body(Body::from(
                        json!({"code": format!("wrong-{attempt}")}).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {attempt}"
            );
        }
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(
                    "192.0.2.99:6001".parse::<SocketAddr>().unwrap(),
                ))
                .body(Body::from(json!({"code": "wrong-21"}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        let view = clear_failures(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        assert_eq!(view["recent_failures"], 0);
        assert_eq!(view["blocked_ips"].as_array().unwrap().len(), 0);

        // New login with fresh access token works, and explicit revoke kills it.
        let token = rotated["token"].as_str().unwrap();
        let response = call(
            Request::builder()
                .method("POST")
                .uri("/api/lan-login")
                .header("host", "192.0.2.50:8787")
                .header("origin", "http://192.0.2.50:8787")
                .header("content-type", "application/json")
                .extension(ConnectInfo(remote_peer(6002)))
                .body(Body::from(json!({"code": token}).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let set_cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_owned();
        let cookie_pair2 = set_cookie.split(';').next().unwrap().to_owned();
        let revoked = revoke_sessions(State(state.clone()), headers("control"))
            .await
            .unwrap()
            .0;
        assert_eq!(revoked["lan_session_count"], 0);
        let response = call(
            Request::builder()
                .uri("/api/tui/preferences")
                .header("host", "192.0.2.50:8787")
                .header("cookie", &cookie_pair2)
                .extension(ConnectInfo(remote_peer(6002)))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
