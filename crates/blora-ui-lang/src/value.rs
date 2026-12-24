// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Runtime values produced by evaluating a program.

use serde::{Deserialize, Serialize};

/// A value in the Blora UI language.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "lowercase")]
pub enum Value {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Value>),
    Obj(Vec<(String, Value)>),
    /// A component instance: `Name(args...)`.
    Node(Node),
    /// One or more action steps bound to a control.
    Action(Vec<ActionStep>),
}

/// A rendered component instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub args: Vec<Value>,
    /// For inputs: the `$variable` the first argument bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
}

/// One step an action performs when triggered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionStep {
    Set {
        var: String,
        value: Value,
    },
    Reset {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        var: Option<String>,
    },
    ToAssistant {
        message: String,
    },
    OpenUrl {
        url: String,
    },
    CopyToClipboard {
        text: String,
    },
}

impl Value {
    #[must_use]
    pub fn truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(value) => *value,
            Self::Num(value) => *value != 0.0 && !value.is_nan(),
            Self::Str(value) => !value.is_empty(),
            Self::List(items) => !items.is_empty(),
            Self::Obj(fields) => !fields.is_empty(),
            Self::Node(_) | Self::Action(_) => true,
        }
    }

    #[must_use]
    pub fn as_num(&self) -> Option<f64> {
        match self {
            Self::Num(value) => Some(*value),
            Self::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Value {
        match self {
            Self::Obj(fields) => fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
                .unwrap_or(Self::Null),
            _ => Self::Null,
        }
    }

    /// Compact display text used in fallback rendering and string coercion.
    #[must_use]
    pub fn display(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Bool(value) => value.to_string(),
            Self::Num(value) => super::eval::format_number(*value),
            Self::Str(value) => value.clone(),
            Self::List(items) => items
                .iter()
                .map(Self::display)
                .collect::<Vec<_>>()
                .join(", "),
            Self::Obj(fields) => fields
                .iter()
                .map(|(key, value)| format!("{key}: {}", value.display()))
                .collect::<Vec<_>>()
                .join(", "),
            Self::Node(node) => format!("[{}]", node.name),
            Self::Action(_) => String::new(),
        }
    }

    #[must_use]
    pub fn equals(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Null, Self::Null) => true,
            (Self::List(a), Self::List(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.equals(y))
            }
            _ => false,
        }
    }
}
