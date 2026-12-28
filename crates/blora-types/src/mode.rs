// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use serde::{Deserialize, Serialize};

/// Shared runtime modes. These are strategies, not separate kernels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Code,
    Work,
    Agent,
    /// Generate images from a description and save them in the workspace.
    Imagine,
    /// Shared group chat session with proactive IM messaging tools.
    Group,
}

impl Mode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Work => "work",
            Self::Agent => "agent",
            Self::Imagine => "imagine",
            Self::Group => "group",
        }
    }

    pub fn parse(value: &str) -> crate::Result<Self> {
        match value {
            "code" => Ok(Self::Code),
            "work" => Ok(Self::Work),
            "agent" => Ok(Self::Agent),
            "imagine" => Ok(Self::Imagine),
            "group" => Ok(Self::Group),
            other => Err(crate::BloraError::Other(format!("unknown mode: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_imagine_and_rejects_unknown() {
        assert_eq!(Mode::parse("imagine").unwrap(), Mode::Imagine);
        assert_eq!(Mode::Imagine.as_str(), "imagine");
        assert!(Mode::parse("picture").is_err());
    }

    #[test]
    fn parses_group_mode() {
        assert_eq!(Mode::parse("group").unwrap(), Mode::Group);
        assert_eq!(Mode::Group.as_str(), "group");
        assert_eq!(serde_json::to_string(&Mode::Group).unwrap(), "\"group\"");
    }
}
