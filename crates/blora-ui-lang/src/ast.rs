// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Abstract syntax for the Blora UI language: one line, one statement.

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    /// `$name`, a reference to mutable local state.
    Var(String),
    /// A bare identifier: an earlier statement or a loop variable.
    Ident(String),
    List(Vec<Expr>),
    Obj(Vec<(String, Expr)>),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    /// A component or action call written as `Name(arg, ...)`.
    Call(String, Vec<Expr>),
    /// A built-in function call written as `@Name(arg, ...)`.
    Func(String, Vec<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Gt,
    Lt,
    Ge,
    Le,
    And,
    Or,
}

/// The left-hand side of a statement.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StmtName {
    /// `name = ...`
    Id(String),
    /// `$name = ...`, declares mutable state.
    Var(String),
}

impl StmtName {
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Id(name) => name.clone(),
            Self::Var(name) => format!("${name}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Statement {
    pub name: StmtName,
    pub expr: Expr,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub statements: Vec<Statement>,
}

impl Program {
    #[must_use]
    pub fn root(&self) -> Option<&Statement> {
        self.statements
            .iter()
            .rev()
            .find(|statement| matches!(&statement.name, StmtName::Id(name) if name == "root"))
    }

    #[must_use]
    pub fn statement(&self, name: &str) -> Option<&Statement> {
        self.statements
            .iter()
            .rev()
            .find(|statement| matches!(&statement.name, StmtName::Id(id) if id == name))
    }

    #[must_use]
    pub fn var_default(&self, name: &str) -> Option<&Statement> {
        self.statements
            .iter()
            .rev()
            .find(|statement| matches!(&statement.name, StmtName::Var(id) if id == name))
    }
}
