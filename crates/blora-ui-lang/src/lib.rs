// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Blora UI Lang: a streaming declarative language for generated interfaces.
//!
//! A model writes a fenced ```` ```blora-ui ```` block of `name = Expr` lines.
//! [`syntax::parse`] turns it into a [`ast::Program`], [`validate::validate`]
//! checks it against the component registry, [`eval::evaluate`] runs it with
//! bounded pure built-ins and local `$variables`, and [`fallback::fallback_text`]
//! flattens it for surfaces that cannot draw components. [`stream::StreamCompiler`]
//! compiles statements incrementally while the model is still writing.

pub mod ast;
pub mod eval;
pub mod fallback;
pub mod prompt;
pub mod registry;
pub mod stream;
pub mod syntax;
pub mod validate;
pub mod value;

pub use ast::{Expr, Program, Statement, StmtName};
pub use eval::{Budget, EvalError, Output, State, evaluate, evaluate_with_state};
pub use fallback::{ascii_table, fallback_text, fallback_text_with_state};
pub use prompt::system_prompt;
pub use registry::{ComponentSpec, FunctionSpec, Param, component, function};
pub use stream::{
    FENCE_LANG, FenceBlock, StreamCompiler, StreamError, StreamUpdate, fence_body, find_fences,
};
pub use syntax::{ParseError, parse, parse_complete};
pub use validate::{ValidateError, validate};
pub use value::{ActionStep, Node, Value};

/// Parse, validate and evaluate a complete program in one step.
///
/// `fallback` is the plain-text rendering at the default (or given) state.
/// Returns the error message as a string for convenience.
pub fn compile_and_render(source: &str, state: &State) -> Result<(Output, String), String> {
    let program = parse(source).map_err(|error| error.to_string())?;
    validate(source, &program).map_err(|error| error.to_string())?;
    let output = evaluate_with_state(&program, state, 1).map_err(|error| error.to_string())?;
    let fallback = fallback_text_with_state(&program, state).map_err(|error| error.to_string())?;
    Ok((output, fallback))
}
