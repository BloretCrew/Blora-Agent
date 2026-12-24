// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Incremental compilation of a fenced ```` ```blora-ui ```` block as it streams.
//!
//! The compiler only parses statements that are already complete, so a half
//! written line never reaches a renderer. Complete statements are validated
//! one by one against the registry; the finished block is checked as a whole
//! with [`crate::validate::validate`].

use std::collections::HashSet;

use crate::ast::{Statement, StmtName};
use crate::syntax::{self, ParseError};
use crate::validate::{self, ValidateError};

/// The language tag of an interface fence.
pub const FENCE_LANG: &str = "blora-ui";

/// One state transition of the stream compiler.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamUpdate {
    /// The full source accumulated so far.
    pub source: String,
    /// Statements that became complete since the previous update.
    pub statements: Vec<Statement>,
    /// A problem in a completed statement, when one is found.
    pub error: Option<StreamError>,
    /// True once the closing fence arrived.
    pub finished: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamError {
    Parse(ParseError),
    Validate(ValidateError),
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(error) => write!(formatter, "{error}"),
            Self::Validate(error) => write!(formatter, "{error}"),
        }
    }
}

/// Incrementally compiles the body of one fenced block.
#[derive(Clone, Debug, Default)]
pub struct StreamCompiler {
    source: String,
    parsed_bytes: usize,
    statement_count: usize,
    failed: bool,
    finished: bool,
    statements: Vec<Statement>,
    defined: HashSet<String>,
    vars: HashSet<String>,
}

impl StreamCompiler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed more source text. Returns the statements that became complete.
    pub fn push(&mut self, delta: &str) -> StreamUpdate {
        if self.finished {
            return self.update(Vec::new(), None);
        }
        self.source.push_str(delta);
        if self.source.len() > validate::MAX_SOURCE_BYTES {
            self.failed = true;
            return self.update(
                Vec::new(),
                Some(StreamError::Validate(ValidateError {
                    message: format!(
                        "the program is over the {} byte limit",
                        validate::MAX_SOURCE_BYTES
                    ),
                })),
            );
        }
        let mut fresh = Vec::new();
        if !self.failed {
            let pending = &self.source[self.parsed_bytes..];
            let (statements, consumed, error) = syntax::parse_complete(pending);
            {
                {
                    if let Some(error) = error {
                        self.failed = true;
                        return self.update(fresh, Some(StreamError::Parse(error)));
                    }
                    if consumed > 0 {
                        for statement in statements {
                            self.statement_count += 1;
                            if self.statement_count > validate::MAX_STATEMENTS {
                                self.failed = true;
                                return self.update(
                                    fresh,
                                    Some(StreamError::Validate(ValidateError {
                                        message: format!(
                                            "the program has over {} statements",
                                            validate::MAX_STATEMENTS
                                        ),
                                    })),
                                );
                            }
                            if let Err(error) = validate::validate_statement_incremental(
                                &statement,
                                &self.defined,
                                &self.vars,
                            ) {
                                self.failed = true;
                                return self.update(fresh, Some(StreamError::Validate(error)));
                            }
                            match &statement.name {
                                StmtName::Id(name) => {
                                    self.defined.insert(name.clone());
                                }
                                StmtName::Var(name) => {
                                    self.vars.insert(name.clone());
                                }
                            }
                            fresh.push(statement.clone());
                            self.statements.push(statement);
                        }
                        self.parsed_bytes += consumed;
                    }
                }
            }
        }
        self.update(fresh, None)
    }

    /// Mark the block complete (closing fence seen). Returns the final update
    /// that also contains the whole-program verdict.
    pub fn finish(&mut self) -> Result<StreamUpdate, StreamError> {
        if self.finished {
            return Err(StreamError::Validate(ValidateError {
                message: "the block already finished".to_owned(),
            }));
        }
        let _ = self.push("");
        self.finished = true;
        if self.failed {
            return Err(StreamError::Validate(ValidateError {
                message: "the program failed validation".to_owned(),
            }));
        }
        let program = crate::ast::Program {
            statements: self.statements.clone(),
        };
        validate::validate(&self.source, &program).map_err(StreamError::Validate)?;
        if self.parsed_bytes != self.source.len() {
            let trailing = self.source[self.parsed_bytes..].trim();
            if !trailing.is_empty() {
                return Err(StreamError::Parse(ParseError {
                    line: 0,
                    message: "the last line is incomplete".to_owned(),
                }));
            }
        }
        Ok(StreamUpdate {
            source: self.source.clone(),
            statements: Vec::new(),
            error: None,
            finished: true,
        })
    }

    /// True when a validation or parse problem stopped the compiler.
    #[must_use]
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    #[must_use]
    pub fn statements(&self) -> &[Statement] {
        &self.statements
    }

    fn update(&self, statements: Vec<Statement>, error: Option<StreamError>) -> StreamUpdate {
        StreamUpdate {
            source: self.source.clone(),
            statements,
            error,
            finished: self.finished,
        }
    }
}

/// Where in an assistant message a fenced interface block sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FenceBlock {
    /// Offset of the opening fence in the message text.
    pub start: usize,
    /// Offset just past the closing fence (or the end of available text).
    pub end: usize,
    /// Offset where the block body ends (start of the closing fence line).
    pub body_end: usize,
    /// Offset where the block body starts.
    pub body_start: usize,
    /// True once the closing fence has been seen.
    pub closed: bool,
}

/// Locate complete or open ```` ```blora-ui ```` fences in `text`.
///
/// Code fences of other languages are skipped as opaque blocks, and a fence
/// inside an already-open fence of another language is not treated as a
/// block. An unterminated `blora-ui` fence is returned with `closed = false`
/// so a streaming client can render what is there.
#[must_use]
pub fn find_fences(text: &str) -> Vec<FenceBlock> {
    let mut blocks = Vec::new();
    let mut offset = 0usize;
    let mut open: Option<(usize, usize, bool)> = None; // (start, body_start, is_ui)
    for line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        let leading_ws = line.len() - trimmed.len();
        let Some(info) = trimmed.strip_prefix("```") else {
            continue;
        };
        let tag = info.trim().trim_end_matches('\r');
        let is_ui = tag == FENCE_LANG;
        if let Some((start, body_start, was_ui)) = open {
            if tag.is_empty() {
                if was_ui {
                    blocks.push(FenceBlock {
                        start,
                        end: offset,
                        body_end: line_start,
                        body_start,
                        closed: true,
                    });
                }
                open = None;
            }
            continue;
        }
        let body_start = line_start + leading_ws + 3 + info.len();
        open = Some((line_start, body_start.min(offset), is_ui));
    }
    if let Some((start, body_start, is_ui)) = open
        && is_ui
    {
        blocks.push(FenceBlock {
            start,
            end: text.len(),
            body_end: text.len(),
            body_start: body_start.min(text.len()),
            closed: false,
        });
    }
    blocks
}

/// The body of a fenced block, excluding the trailing newline before the
/// closing fence.
#[must_use]
pub fn fence_body<'a>(text: &'a str, block: &FenceBlock) -> &'a str {
    let body = &text[block.body_start..block.body_end];
    if !block.closed {
        return body;
    }
    let body = body.strip_suffix('\n').unwrap_or(body);
    body.strip_suffix('\r').unwrap_or(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_closed_and_open_fences() {
        let text = "pre\n```blora-ui\nroot = Col([Text(\"a\")], 2)\n```\npost";
        let blocks = find_fences(text);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].closed);
        assert_eq!(fence_body(text, &blocks[0]), "root = Col([Text(\"a\")], 2)");

        let partial = "pre\n```blora-ui\nroot = Col([Text(\"a";
        let blocks = find_fences(partial);
        assert_eq!(blocks.len(), 1);
        assert!(!blocks[0].closed);
        assert_eq!(fence_body(partial, &blocks[0]), "root = Col([Text(\"a");
    }

    #[test]
    fn ignores_other_languages_and_nested_ui_tag() {
        let text = "```js\nlet x = 1;\n```\n```blora-ui\nroot = Divider()\n```";
        let blocks = find_fences(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(fence_body(text, &blocks[0]), "root = Divider()");
        let inside_other = "```markdown\n```blora-ui\nroot = Divider()\n```\n```";
        assert!(find_fences(inside_other).is_empty());
    }

    #[test]
    fn open_fence_body_includes_statements() {
        let text = "前言\n```blora-ui\n$n = 1\n";
        let blocks = find_fences(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(fence_body(text, &blocks[0]), "$n = 1\n");
        let mut compiler = StreamCompiler::new();
        let update = compiler.push(fence_body(text, &blocks[0]));
        assert_eq!(update.statements.len(), 1);
    }

    #[test]
    fn stream_compiler_emits_only_complete_statements() {
        let mut compiler = StreamCompiler::new();
        let update = compiler.push("$n = 1\nroot = Col([Te");
        assert_eq!(update.statements.len(), 1);
        assert!(update.error.is_none());
        let update = compiler.push("xt(\"n\"), Badge($n)], 2)\n");
        assert_eq!(update.statements.len(), 1);
        let finished = compiler
            .finish()
            .map_err(|error| error.to_string())
            .expect("valid program");
        assert!(finished.finished);
    }

    #[test]
    fn stream_compiler_reports_unknown_component() {
        let mut compiler = StreamCompiler::new();
        let update = compiler.push("root = Frobnicator(\"x\")\n");
        assert!(update.error.is_some());
        assert!(compiler.has_failed());
    }
}
