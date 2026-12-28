// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Platform adapter registry (extend here to add Telegram / Discord / Slack / etc. in later batches).

pub(crate) mod bluebubbles;
pub(crate) mod feishu;
pub(crate) mod qq;
pub(crate) mod snowluma;
pub(crate) mod wecom;
pub(crate) mod weixin;

use super::adapter::ChannelAdapter;
use blora_types::channels::{ChannelConfig, ChannelStore};
use std::sync::Arc;

pub(crate) fn build_adapter(
    cfg: &ChannelConfig,
    store: Arc<ChannelStore>,
    snowluma_registry: &Arc<snowluma::SnowLumaRegistry>,
) -> Result<Arc<dyn ChannelAdapter>, String> {
    cfg.validate(true)?;
    match cfg.platform.as_str() {
        "weixin" => Ok(Arc::new(weixin::WeixinAdapter::new(cfg, store))),
        "feishu" => Ok(Arc::new(feishu::FeishuAdapter::new(cfg))),
        "wecom" => Ok(Arc::new(wecom::WeComAdapter::new(cfg))),
        "bluebubbles" => Ok(Arc::new(bluebubbles::BlueBubblesAdapter::new(cfg))),
        "qq" => Ok(Arc::new(qq::QqAdapter::new_with_store(cfg, store))),
        "snowluma" => {
            let adapter = snowluma::SnowLumaAdapter::new(cfg);
            snowluma_registry.register(&cfg.id, &adapter.shared());
            Ok(Arc::new(adapter))
        }
        other => Err(format!("尚未实现平台适配器: {other}")),
    }
}
