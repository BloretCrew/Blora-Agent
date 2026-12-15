// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::thread::Scope;

use crate::{add_provider, crewrouter, view};

#[derive(Default)]
pub(super) struct ProviderJobs {
    catalog: add_provider::CatalogLoad,
    oauth: add_provider::OAuthPoll,
    connect: add_provider::ConnectPoll,
    models: crewrouter::ModelLoads,
}

impl ProviderJobs {
    pub(super) fn drain<'scope>(
        &mut self,
        scope: &'scope Scope<'scope, '_>,
        mut add_dialog: Option<&mut view::AddProviderDialog>,
        provider_dialog: Option<&mut view::ProviderDialog>,
    ) -> Option<blora_catalog::SavedProvider> {
        self.catalog.drain(add_dialog.as_deref_mut());
        let connection = self.oauth.drain(add_dialog.as_deref_mut());
        if let Some(connection) = connection.as_ref() {
            self.models.load_library(connection.clone(), scope);
        }
        let saved = self.connect.drain(add_dialog);
        self.models.drain(provider_dialog);
        saved
    }

    pub(super) fn catalog_loading(&self) -> bool {
        self.catalog.loading()
            || self.models.loading()
            || self.oauth.loading()
            || self.connect.loading()
    }

    pub(super) fn open_catalog<'scope>(
        &mut self,
        scope: &'scope Scope<'scope, '_>,
    ) -> view::AddProviderDialog {
        self.catalog.open(scope)
    }

    pub(super) fn handle_add_key<'scope>(
        &mut self,
        dialog: &mut view::AddProviderDialog,
        key: crossterm::event::KeyCode,
        scope: &'scope Scope<'scope, '_>,
    ) -> add_provider::KeyOutcome {
        add_provider::handle_key(dialog, &mut self.oauth, &mut self.connect, key, scope)
    }

    pub(super) fn handle_add_action<'scope>(
        &mut self,
        dialog: &mut view::AddProviderDialog,
        action: view::AddProviderAction,
        scope: &'scope Scope<'scope, '_>,
    ) -> add_provider::KeyOutcome {
        add_provider::handle_action(dialog, &mut self.oauth, &mut self.connect, action, scope)
    }

    pub(super) fn ensure_library<'scope>(
        &mut self,
        dialog: &mut view::ProviderDialog,
        scope: &'scope Scope<'scope, '_>,
    ) {
        self.models.ensure_library(dialog, scope);
    }

    pub(super) fn load_models<'scope>(
        &mut self,
        dialog: &mut view::ProviderDialog,
        team: usize,
        provider: usize,
        scope: &'scope Scope<'scope, '_>,
    ) {
        self.models.load_models(dialog, team, provider, scope);
    }
}
