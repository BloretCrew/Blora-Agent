// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Static validation of a parsed program against the component registry.

use std::collections::HashSet;

use crate::ast::{Expr, Program, StmtName, UnOp};
use crate::registry;

/// Limits applied to one program.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
pub const MAX_STATEMENTS: usize = 500;
pub const MAX_NESTING: usize = 48;
pub const MAX_SVG_NODES: usize = 150;

/// A validation failure. Messages are written for the model to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidateError {
    pub message: String,
}

impl std::fmt::Display for ValidateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ValidateError {}

fn fail<T>(message: impl Into<String>) -> Result<T, ValidateError> {
    Err(ValidateError {
        message: message.into(),
    })
}

/// Validate a parsed program against the registry and the language rules.
pub fn validate(source: &str, program: &Program) -> Result<(), ValidateError> {
    if source.len() > MAX_SOURCE_BYTES {
        return fail(format!(
            "the program is {} bytes, over the {MAX_SOURCE_BYTES} byte limit",
            source.len()
        ));
    }
    if program.statements.len() > MAX_STATEMENTS {
        return fail(format!(
            "the program has {} statements, over the {MAX_STATEMENTS} statement limit",
            program.statements.len()
        ));
    }
    if program.root().is_none() {
        return fail("every program must define `root = Col(...)`");
    }
    let mut defined: HashSet<String> = HashSet::new();
    let mut var_defined: HashSet<String> = HashSet::new();
    for statement in &program.statements {
        match &statement.name {
            StmtName::Var(name) => {
                if var_defined.contains(name) {
                    return fail(format!(
                        "line {}: ${name} is declared more than once",
                        statement.line
                    ));
                }
                if !is_literal(&statement.expr) {
                    return fail(format!(
                        "line {}: ${name} defaults must be literals (numbers, strings, lists, objects, booleans or null), never expressions or @calls",
                        statement.line
                    ));
                }
                var_defined.insert(name.clone());
            }
            StmtName::Id(name) => {
                if name == "root" && defined.contains(name) {
                    return fail(format!(
                        "line {}: root is defined more than once",
                        statement.line
                    ));
                }
                defined.insert(name.clone());
            }
        }
    }

    let mut checker = Checker {
        defined: &defined,
        var_defined: &var_defined,
        used: HashSet::new(),
        var_used: HashSet::new(),
        svg_nodes: 0,
        depth: 0,
        in_svg: false,
        loop_scopes: Vec::new(),
    };
    for statement in &program.statements {
        checker.depth = 0;
        checker.in_svg = false;
        checker.check_expr(&statement.expr, statement.line)?;
    }
    for statement in &program.statements {
        match &statement.name {
            StmtName::Id(name) => {
                if name != "root" && !checker.used.contains(name) {
                    return fail(format!(
                        "line {}: `{name}` is defined but never used by another statement or by root",
                        statement.line
                    ));
                }
            }
            StmtName::Var(name) => {
                if !checker.var_used.contains(name) {
                    return fail(format!(
                        "line {}: ${name} is declared but never read; bind it to an input or use it in an expression",
                        statement.line
                    ));
                }
            }
        }
    }
    Ok(())
}

fn is_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Null | Expr::Bool(_) | Expr::Num(_) | Expr::Str(_) => true,
        Expr::List(items) => items.iter().all(is_literal),
        Expr::Obj(fields) => fields.iter().all(|(_, value)| is_literal(value)),
        Expr::Unary(UnOp::Neg, inner) => matches!(inner.as_ref(), Expr::Num(_)),
        _ => false,
    }
}

struct Checker<'a> {
    defined: &'a HashSet<String>,
    var_defined: &'a HashSet<String>,
    used: HashSet<String>,
    var_used: HashSet<String>,
    svg_nodes: usize,
    depth: usize,
    in_svg: bool,
    loop_scopes: Vec<String>,
}

impl Checker<'_> {
    fn check_expr(&mut self, expr: &Expr, line: usize) -> Result<(), ValidateError> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return fail(format!(
                "line {line}: expressions are nested more than {MAX_NESTING} levels deep"
            ));
        }
        let result = self.check_expr_inner(expr, line);
        self.depth -= 1;
        result
    }

    fn is_defined(&self, name: &str) -> bool {
        self.defined.contains(name) || self.loop_scopes.iter().any(|scope| scope == name)
    }

    fn check_expr_inner(&mut self, expr: &Expr, line: usize) -> Result<(), ValidateError> {
        match expr {
            Expr::Null | Expr::Bool(_) | Expr::Num(_) | Expr::Str(_) => Ok(()),
            Expr::Var(name) => {
                if !self.var_defined.contains(name) {
                    return fail(format!(
                        "line {line}: ${name} is used before it is declared; add `${name} = <default>` first"
                    ));
                }
                self.var_used.insert(name.clone());
                Ok(())
            }
            Expr::Ident(name) => {
                if !self.is_defined(name) {
                    return fail(format!(
                        "line {line}: `{name}` is not defined; define it on an earlier line"
                    ));
                }
                if self.defined.contains(name) {
                    self.used.insert(name.clone());
                }
                Ok(())
            }
            Expr::List(items) => {
                for item in items {
                    self.check_expr(item, line)?;
                }
                Ok(())
            }
            Expr::Obj(fields) => {
                for (_, value) in fields {
                    self.check_expr(value, line)?;
                }
                Ok(())
            }
            Expr::Member(base, _) => self.check_expr(base, line),
            Expr::Index(base, index) => {
                self.check_expr(base, line)?;
                self.check_expr(index, line)
            }
            Expr::Unary(_, inner) => self.check_expr(inner, line),
            Expr::Binary(_, left, right) => {
                self.check_expr(left, line)?;
                self.check_expr(right, line)
            }
            Expr::Ternary(condition, then_branch, else_branch) => {
                self.check_expr(condition, line)?;
                self.check_expr(then_branch, line)?;
                self.check_expr(else_branch, line)
            }
            Expr::Func(name, args) => self.check_function(name, args, line),
            Expr::Call(name, args) => self.check_call(name, args, line),
        }
    }

    fn check_function(
        &mut self,
        name: &str,
        args: &[Expr],
        line: usize,
    ) -> Result<(), ValidateError> {
        if registry::is_action(name) {
            return self.check_action(name, args, line);
        }
        let Some(spec) = registry::function(name) else {
            return fail(format!(
                "line {line}: @{name} is not a built-in function; only the listed @functions exist"
            ));
        };
        if args.len() < spec.min_args || args.len() > spec.max_args {
            let expected = if spec.min_args == spec.max_args {
                format!("{}", spec.min_args)
            } else {
                format!("{} to {}", spec.min_args, spec.max_args)
            };
            return fail(format!(
                "line {line}: @{name} takes {expected} argument(s), got {}",
                args.len()
            ));
        }
        if name == "Each" {
            let Some(Expr::Str(var_name)) = args.get(1) else {
                return fail(format!(
                    "line {line}: @Each's second argument must be a string naming the loop variable"
                ));
            };
            if var_name.is_empty() {
                return fail(format!("line {line}: @Each needs a loop variable name"));
            }
            self.check_expr(&args[0], line)?;
            self.loop_scopes.push(var_name.clone());
            let result = self.check_expr(&args[2], line);
            self.loop_scopes.pop();
            return result;
        }
        for arg in args {
            self.check_expr(arg, line)?;
        }
        Ok(())
    }

    fn check_call(&mut self, name: &str, args: &[Expr], line: usize) -> Result<(), ValidateError> {
        if registry::is_action(name) {
            return self.check_action(name, args, line);
        }
        if name == "Action" {
            for arg in args {
                self.check_expr(arg, line)?;
            }
            return Ok(());
        }
        let Some(spec) = registry::component(name) else {
            return fail(format!(
                "line {line}: `{name}` is not a component in this library; use only the listed components"
            ));
        };
        if self.in_svg && !spec.is_drawing {
            return fail(format!(
                "line {line}: Svg may only contain drawing shapes (G, Circle, Ellipse, Rect, Line, Path, Polyline, Polygon, SvgText), found {name}"
            ));
        }
        let required = spec.params.iter().filter(|param| !param.optional).count();
        if args.len() < required || args.len() > spec.params.len() {
            let expected = if required == spec.params.len() {
                format!("{}", required)
            } else {
                format!("{required} to {}", spec.params.len())
            };
            return fail(format!(
                "line {line}: {name} takes {expected} argument(s), got {}",
                args.len()
            ));
        }
        if spec.is_input {
            match args.first() {
                Some(Expr::Var(_)) => {}
                _ => {
                    return fail(format!(
                        "line {line}: {name}'s first argument must be a $variable, e.g. {name}($value, ...)"
                    ));
                }
            }
        }
        if spec.name == "Svg" || spec.is_drawing {
            self.svg_nodes += 1;
            if self.svg_nodes > MAX_SVG_NODES {
                return fail(format!("the drawing has more than {MAX_SVG_NODES} shapes"));
            }
        }
        if (spec.name == "Button" || spec.name == "Pressable")
            && args.len() > 1
            && !is_action_expr(&args[1])
        {
            return fail(format!(
                "line {line}: {}'s second argument must be an action like @Set($var, value) or Action([@Set(...), ...])",
                spec.name
            ));
        }
        for (index, arg) in args.iter().enumerate() {
            if let Some(param) = spec.params.get(index)
                && !param.choices.is_empty()
                && let Expr::Str(literal) = arg
                && !param.choices.contains(&literal.as_str())
            {
                return fail(format!(
                    "line {line}: {name}'s `{}` must be one of {:?}, got \"{literal}\"",
                    param.name, param.choices
                ));
            }
        }
        let previous_svg = self.in_svg;
        if name == "Svg" {
            self.in_svg = true;
        }
        let mut result = Ok(());
        for arg in args {
            result = self.check_expr(arg, line);
            if result.is_err() {
                break;
            }
        }
        self.in_svg = previous_svg;
        result
    }

    fn check_action(
        &mut self,
        name: &str,
        args: &[Expr],
        line: usize,
    ) -> Result<(), ValidateError> {
        match name {
            "Set" => {
                if args.len() != 2 {
                    return fail(format!("line {line}: @Set($var, value) takes 2 arguments"));
                }
                match &args[0] {
                    Expr::Var(var) => {
                        if !self.var_defined.contains(var) {
                            return fail(format!(
                                "line {line}: @Set(${var}, ...) targets an undeclared variable; declare `${var} = <default>`"
                            ));
                        }
                        self.var_used.insert(var.clone());
                    }
                    _ => {
                        return fail(format!(
                            "line {line}: @Set's first argument must be a $variable"
                        ));
                    }
                }
                self.check_expr(&args[1], line)
            }
            "Reset" => {
                if args.len() > 1 {
                    return fail(format!(
                        "line {line}: @Reset() takes no argument or one $variable"
                    ));
                }
                if let Some(Expr::Var(var)) = args.first() {
                    if !self.var_defined.contains(var) {
                        return fail(format!(
                            "line {line}: @Reset(${var}) targets an undeclared variable"
                        ));
                    }
                    self.var_used.insert(var.clone());
                    return Ok(());
                }
                if !args.is_empty() {
                    return fail(format!("line {line}: @Reset() takes a $variable"));
                }
                for var in self.var_defined.clone() {
                    self.var_used.insert(var);
                }
                Ok(())
            }
            "ToAssistant" | "OpenUrl" | "CopyToClipboard" => {
                if args.len() != 1 {
                    return fail(format!("line {line}: @{name}(...) takes 1 argument"));
                }
                if name == "OpenUrl"
                    && let Expr::Str(url) = &args[0]
                    && !(url.starts_with("https://")
                        || url.starts_with("http://")
                        || url.starts_with("mailto:"))
                {
                    return fail(format!(
                        "line {line}: @OpenUrl only accepts http(s) or mailto URLs"
                    ));
                }
                self.check_expr(&args[0], line)
            }
            other => fail(format!("line {line}: @{other} is not an action")),
        }
    }
}

fn is_action_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Func(name, _) => registry::is_action(name),
        Expr::Call(name, _) => name == "Action",
        Expr::Ident(_) | Expr::Ternary(..) => true,
        _ => false,
    }
}

/// Validate one statement while a program streams in, given the names and
/// variables defined by earlier statements. Whole-program rules (root, use
/// counts) are checked later by [`validate`].
pub fn validate_statement_incremental(
    statement: &crate::ast::Statement,
    defined: &HashSet<String>,
    var_defined: &HashSet<String>,
) -> Result<(), ValidateError> {
    let mut names = defined.clone();
    let mut vars = var_defined.clone();
    match &statement.name {
        StmtName::Id(name) => {
            names.insert(name.clone());
        }
        StmtName::Var(name) => {
            if vars.contains(name) {
                return fail(format!(
                    "line {}: ${name} is declared more than once",
                    statement.line
                ));
            }
            if !is_literal(&statement.expr) {
                return fail(format!(
                    "line {}: ${name} defaults must be literals",
                    statement.line
                ));
            }
            vars.insert(name.clone());
        }
    }
    let mut checker = Checker {
        defined: &names,
        var_defined: &vars,
        used: HashSet::new(),
        var_used: HashSet::new(),
        svg_nodes: 0,
        depth: 0,
        in_svg: false,
        loop_scopes: Vec::new(),
    };
    checker.check_expr(&statement.expr, statement.line)
}
