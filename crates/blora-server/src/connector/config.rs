// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Connector configuration file persistence and URL validation.
//!
//! The implementation lives in `blora_crewrouter::connector_config` so the
//! daemon and the TUI share a single copy of the rules.

pub(crate) use blora_crewrouter::connector_config::*;
