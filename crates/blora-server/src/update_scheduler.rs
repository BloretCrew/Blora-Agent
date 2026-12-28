// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::PathBuf;
use std::time::Duration;

use blora_updater::{Updater, UpdaterOptions};

/// Spawn the daemon's background auto-update loop. Returns the task handle so
/// server shutdown can abort it immediately if it hasn't finished.
pub fn spawn_scheduler(
    home: PathBuf,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let interval_hours = tokio::task::spawn_blocking({
                let home = home.clone();
                move || {
                    Updater::new(UpdaterOptions::from_env(home))
                        .load_config()
                        .check_interval_hours
                }
            })
            .await
            .unwrap_or(6)
            .max(1);

            let tick_home = home.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                let updater = Updater::new(UpdaterOptions::from_env(tick_home.clone()));
                let summary = updater.background_tick();
                if summary.starts_with("apply-started") || summary.starts_with("staged-") {
                    blora_updater::apply::cleanup_stale(&updater);
                }
                summary
            })
            .await
            .unwrap_or_else(|e| format!("task-error: {e}"));

            if outcome.starts_with("apply-started") {
                // Helper is restarting the daemon; this process is about to exit.
                tracing::info!(%outcome, "auto-update apply started");
                break;
            } else if outcome != "up-to-date" && outcome != "off" {
                tracing::debug!(%outcome, "auto-update tick");
            }

            let sleep_secs = interval_hours * 3600;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {}
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    })
}
