// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared browser sessions, CDP screen streaming, visual editing, and traces.

pub mod cdp;
pub mod policy;
pub mod proxy;
pub mod service;
pub mod state;
pub mod types;

pub use policy::{validate_url, validate_url_with_policy};
pub use service::{
    BrowserService, BrowserSession, KeyCommand, MouseCommand, default_session, service,
};
pub use types::{
    BrowserEvent, BrowserOutput, BrowserRequest, BrowserState, Bundle, HumanAction, Locator,
    Viewport, VisualOp,
};
