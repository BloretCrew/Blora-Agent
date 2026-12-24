// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Lexer and recursive-descent parser for the line-oriented Blora UI language.

use crate::ast::{BinOp, Expr, Program, Statement, StmtName, UnOp};

/// A parse failure, positioned by 1-based line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl ParseError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    Var(String),
    Func(String),
    Num(f64),
    Str(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Dot,
    Question,
    Op(String),
    Newline,
}

impl Token {
    fn describe(&self) -> String {
        match self {
            Self::Ident(name) | Self::Var(name) | Self::Func(name) => name.clone(),
            Self::Num(value) => value.to_string(),
            Self::Str(_) => "string".to_owned(),
            Self::Newline => "end of line".to_owned(),
            Self::LParen => "(".to_owned(),
            Self::RParen => ")".to_owned(),
            Self::LBracket => "[".to_owned(),
            Self::RBracket => "]".to_owned(),
            Self::LBrace => "{".to_owned(),
            Self::RBrace => "}".to_owned(),
            Self::Comma => ",".to_owned(),
            Self::Colon => ":".to_owned(),
            Self::Dot => ".".to_owned(),
            Self::Question => "?".to_owned(),
            Self::Op(op) => op.clone(),
        }
    }
}

/// Tokenize one source string. `incomplete` is true when the input ends in the
/// middle of a string or comment, so a streaming caller should wait for more.
fn tokenize(source: &str) -> Result<(Vec<(Token, usize)>, bool), ParseError> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut line = 1usize;
    let len = chars.len();
    while index < len {
        let ch = chars[index];
        if ch == '\n' {
            tokens.push((Token::Newline, line));
            line += 1;
            index += 1;
            continue;
        }
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        if ch == '/' && chars.get(index + 1) == Some(&'/') {
            while index < len && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if ch == '"' {
            let start_line = line;
            index += 1;
            let mut value = String::new();
            let mut closed = false;
            while index < len {
                let current = chars[index];
                if current == '"' {
                    closed = true;
                    index += 1;
                    break;
                }
                if current == '\\' {
                    index += 1;
                    let Some(escaped) = chars.get(index).copied() else {
                        break;
                    };
                    match escaped {
                        'n' => value.push('\n'),
                        't' => value.push('\t'),
                        'r' => value.push('\r'),
                        '"' => value.push('"'),
                        '\\' => value.push('\\'),
                        '/' => value.push('/'),
                        'u' => {
                            let hex: String = chars
                                .get(index + 1..index + 5)
                                .map(|slice| slice.iter().collect())
                                .unwrap_or_default();
                            if let Some(decoded) =
                                u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                            {
                                value.push(decoded);
                                index += 4;
                            }
                        }
                        other => value.push(other),
                    }
                    index += 1;
                    continue;
                }
                value.push(current);
                index += 1;
            }
            if !closed {
                return Ok((tokens, true));
            }
            tokens.push((Token::Str(value), start_line));
            continue;
        }
        if ch.is_ascii_digit()
            || (ch == '.' && chars.get(index + 1).is_some_and(char::is_ascii_digit))
        {
            let start = index;
            while index < len && (chars[index].is_ascii_digit() || chars[index] == '.') {
                index += 1;
            }
            let text: String = chars[start..index].iter().collect();
            let value = text
                .parse::<f64>()
                .map_err(|_| ParseError::new(line, format!("bad number `{text}`")))?;
            tokens.push((Token::Num(value), line));
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = index;
            while index < len && (chars[index].is_ascii_alphanumeric() || chars[index] == '_') {
                index += 1;
            }
            let name: String = chars[start..index].iter().collect();
            tokens.push((Token::Ident(name), line));
            continue;
        }
        if ch == '$' || ch == '@' {
            let start = index + 1;
            let mut end = start;
            while end < len && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            if end == start {
                return Err(ParseError::new(
                    line,
                    format!("`{ch}` must be followed by a name"),
                ));
            }
            let name: String = chars[start..end].iter().collect();
            tokens.push((
                if ch == '$' {
                    Token::Var(name)
                } else {
                    Token::Func(name)
                },
                line,
            ));
            index = end;
            continue;
        }
        let two: String = chars[index..(index + 2).min(len)].iter().collect();
        if matches!(two.as_str(), "==" | "!=" | ">=" | "<=" | "&&" | "||") {
            tokens.push((Token::Op(two), line));
            index += 2;
            continue;
        }
        match ch {
            '(' => tokens.push((Token::LParen, line)),
            ')' => tokens.push((Token::RParen, line)),
            '[' => tokens.push((Token::LBracket, line)),
            ']' => tokens.push((Token::RBracket, line)),
            '{' => tokens.push((Token::LBrace, line)),
            '}' => tokens.push((Token::RBrace, line)),
            ',' => tokens.push((Token::Comma, line)),
            ':' => tokens.push((Token::Colon, line)),
            '.' => tokens.push((Token::Dot, line)),
            '?' => tokens.push((Token::Question, line)),
            '=' | '+' | '-' | '*' | '/' | '%' | '>' | '<' | '!' => {
                tokens.push((Token::Op(ch.to_string()), line));
            }
            other => {
                return Err(ParseError::new(
                    line,
                    format!("unexpected character `{other}`"),
                ));
            }
        }
        index += 1;
    }
    Ok((tokens, false))
}

struct Parser {
    tokens: Vec<(Token, usize)>,
    pos: usize,
    line: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos).map(|(token, _)| token)
    }

    fn advance(&mut self) -> Option<(Token, usize)> {
        let item = self.tokens.get(self.pos).cloned();
        if item.is_some() {
            self.pos += 1;
        }
        item
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T, ParseError> {
        let line = self
            .tokens
            .get(self.pos)
            .map_or(self.line, |(_, line)| *line);
        Err(ParseError::new(line, message))
    }

    fn expect(&mut self, expected: Token) -> Result<(), ParseError> {
        match self.peek() {
            Some(token) if *token == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(token) => self.error(format!(
                "expected `{}`, found `{}`",
                expected.describe(),
                token.describe()
            )),
            None => self.error(format!("expected `{}`", expected.describe())),
        }
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Some(Token::Newline)) {
            self.pos += 1;
        }
    }

    fn parse_program(&mut self) -> Result<Program, ParseError> {
        let mut statements = Vec::new();
        loop {
            self.skip_newlines();
            if self.peek().is_none() {
                break;
            }
            let (name, line) = self.parse_statement_name()?;
            self.line = line;
            match self.peek() {
                Some(Token::Op(op)) if op == "=" => {
                    self.pos += 1;
                }
                Some(token) => {
                    return self.error(format!(
                        "expected `=` after `{}`, found `{}`",
                        name.label(),
                        token.describe()
                    ));
                }
                None => return self.error("expected `=`"),
            }
            let expr = self.parse_expr(0)?;
            match self.peek() {
                None | Some(Token::Newline) => {}
                Some(token) => {
                    return self.error(format!(
                        "unexpected `{}` after the expression",
                        token.describe()
                    ));
                }
            }
            statements.push(Statement { name, expr, line });
        }
        Ok(Program { statements })
    }

    fn parse_statement_name(&mut self) -> Result<(StmtName, usize), ParseError> {
        match self.advance() {
            Some((Token::Ident(name), line)) => Ok((StmtName::Id(name), line)),
            Some((Token::Var(name), line)) => Ok((StmtName::Var(name), line)),
            Some((token, _)) => self.error(format!(
                "a statement must start with a name, found `{}`",
                token.describe()
            )),
            None => self.error("expected a statement"),
        }
    }

    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_unary()?;
        while let Some(token) = self.peek().cloned() {
            if token == Token::Question {
                if min_prec > 1 {
                    break;
                }
                self.pos += 1;
                let then_branch = self.parse_expr(0)?;
                self.expect(Token::Colon)?;
                let else_branch = self.parse_expr(1)?;
                lhs = Expr::Ternary(Box::new(lhs), Box::new(then_branch), Box::new(else_branch));
                continue;
            }
            let Some((op, prec)) = binary_op(&token) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_expr(prec + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        match self.peek() {
            Some(Token::Op(op)) if op == "!" => {
                self.pos += 1;
                Ok(Expr::Unary(UnOp::Not, Box::new(self.parse_unary()?)))
            }
            Some(Token::Op(op)) if op == "-" => {
                self.pos += 1;
                Ok(Expr::Unary(UnOp::Neg, Box::new(self.parse_unary()?)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Token::Dot) => {
                    self.pos += 1;
                    match self.advance() {
                        Some((Token::Ident(name), _)) => {
                            expr = Expr::Member(Box::new(expr), name);
                        }
                        Some((Token::Func(name), _)) => {
                            expr = Expr::Member(Box::new(expr), name);
                        }
                        Some((token, _)) => {
                            return self.error(format!(
                                "expected a field name after `.`, found `{}`",
                                token.describe()
                            ));
                        }
                        None => return self.error("expected a field name after `.`"),
                    }
                }
                Some(Token::LBracket) => {
                    self.pos += 1;
                    let index = self.parse_expr(0)?;
                    self.expect(Token::RBracket)?;
                    expr = Expr::Index(Box::new(expr), Box::new(index));
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_args(&mut self) -> Result<Vec<Expr>, ParseError> {
        self.expect(Token::LParen)?;
        let mut args = Vec::new();
        self.skip_newlines();
        if matches!(self.peek(), Some(Token::RParen)) {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            self.skip_newlines();
            args.push(self.parse_expr(0)?);
            self.skip_newlines();
            match self.peek() {
                Some(Token::Comma) => {
                    self.pos += 1;
                    self.skip_newlines();
                    if matches!(self.peek(), Some(Token::RParen)) {
                        self.pos += 1;
                        break;
                    }
                }
                Some(Token::RParen) => {
                    self.pos += 1;
                    break;
                }
                Some(token) => {
                    return self
                        .error(format!("expected `,` or `)`, found `{}`", token.describe()));
                }
                None => return self.error("expected `)`"),
            }
        }
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        self.skip_newlines_inside();
        let Some((token, _)) = self.advance() else {
            return self.error("expected an expression");
        };
        match token {
            Token::Num(value) => Ok(Expr::Num(value)),
            Token::Str(value) => Ok(Expr::Str(value)),
            Token::Var(name) => Ok(Expr::Var(name)),
            Token::Ident(name) => match name.as_str() {
                "true" => Ok(Expr::Bool(true)),
                "false" => Ok(Expr::Bool(false)),
                "null" => Ok(Expr::Null),
                _ => {
                    if matches!(self.peek(), Some(Token::LParen)) {
                        let args = self.parse_args()?;
                        Ok(Expr::Call(name, args))
                    } else {
                        Ok(Expr::Ident(name))
                    }
                }
            },
            Token::Func(name) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    let args = self.parse_args()?;
                    Ok(Expr::Func(name, args))
                } else {
                    Err(ParseError::new(
                        self.line,
                        format!("`@{name}` must be called with parentheses"),
                    ))
                }
            }
            Token::LParen => {
                let inner = self.parse_expr(0)?;
                self.skip_newlines();
                self.expect(Token::RParen)?;
                Ok(inner)
            }
            Token::LBracket => {
                let mut items = Vec::new();
                self.skip_newlines();
                if matches!(self.peek(), Some(Token::RBracket)) {
                    self.pos += 1;
                    return Ok(Expr::List(items));
                }
                loop {
                    self.skip_newlines();
                    items.push(self.parse_expr(0)?);
                    self.skip_newlines();
                    match self.peek() {
                        Some(Token::Comma) => {
                            self.pos += 1;
                            self.skip_newlines();
                            if matches!(self.peek(), Some(Token::RBracket)) {
                                self.pos += 1;
                                break;
                            }
                        }
                        Some(Token::RBracket) => {
                            self.pos += 1;
                            break;
                        }
                        Some(token) => {
                            return self.error(format!(
                                "expected `,` or `]`, found `{}`",
                                token.describe()
                            ));
                        }
                        None => return self.error("expected `]`"),
                    }
                }
                Ok(Expr::List(items))
            }
            Token::LBrace => {
                let mut fields = Vec::new();
                self.skip_newlines();
                if matches!(self.peek(), Some(Token::RBrace)) {
                    self.pos += 1;
                    return Ok(Expr::Obj(fields));
                }
                loop {
                    self.skip_newlines();
                    let key = match self.advance() {
                        Some((Token::Ident(name), _))
                        | Some((Token::Func(name), _))
                        | Some((Token::Str(name), _)) => name,
                        Some((Token::Var(name), _)) => format!("${name}"),
                        Some((other, _)) => {
                            return self.error(format!(
                                "object keys must be names or strings, found `{}`",
                                other.describe()
                            ));
                        }
                        None => return self.error("expected an object key"),
                    };
                    self.expect(Token::Colon)?;
                    let value = self.parse_expr(0)?;
                    fields.push((key, value));
                    self.skip_newlines();
                    match self.peek() {
                        Some(Token::Comma) => {
                            self.pos += 1;
                            self.skip_newlines();
                            if matches!(self.peek(), Some(Token::RBrace)) {
                                self.pos += 1;
                                break;
                            }
                        }
                        Some(Token::RBrace) => {
                            self.pos += 1;
                            break;
                        }
                        Some(other) => {
                            return self.error(format!(
                                "expected `,` or `}}`, found `{}`",
                                other.describe()
                            ));
                        }
                        None => return self.error("expected `}`"),
                    }
                }
                Ok(Expr::Obj(fields))
            }
            other => Err(ParseError::new(
                self.line,
                format!("unexpected `{}`", other.describe()),
            )),
        }
    }

    fn skip_newlines_inside(&mut self) {
        // Newlines inside calls, lists and objects are already skipped by the
        // argument parsers; a newline right after an operator is also allowed
        // by leaving it untouched here.
    }
}

fn binary_op(token: &Token) -> Option<(BinOp, u8)> {
    let Token::Op(op) = token else {
        return None;
    };
    Some(match op.as_str() {
        "||" => (BinOp::Or, 2),
        "&&" => (BinOp::And, 3),
        "==" => (BinOp::Eq, 4),
        "!=" => (BinOp::Ne, 4),
        ">" => (BinOp::Gt, 5),
        "<" => (BinOp::Lt, 5),
        ">=" => (BinOp::Ge, 5),
        "<=" => (BinOp::Le, 5),
        "+" => (BinOp::Add, 6),
        "-" => (BinOp::Sub, 6),
        "*" => (BinOp::Mul, 7),
        "/" => (BinOp::Div, 7),
        "%" => (BinOp::Rem, 7),
        _ => return None,
    })
}

/// Parse a complete program. A trailing expression on a line without a newline
/// is accepted.
pub fn parse(source: &str) -> Result<Program, ParseError> {
    let (tokens, incomplete) = tokenize(source)?;
    if incomplete {
        return Err(ParseError::new(0, "unterminated string"));
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        line: 1,
    };
    parser.parse_program()
}

/// Split `source` into the byte offset where the trailing, not-yet-complete
/// statement starts. Everything before that offset is safe to parse for
/// streaming: every statement there ended at a top-level newline.
#[must_use]
pub fn complete_prefix_len(source: &str) -> usize {
    let chars: Vec<(usize, char)> = source.char_indices().collect();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut last_complete = 0usize;
    let mut index = 0;
    let mut in_line_comment = false;
    while index < chars.len() {
        let (offset, ch) = chars[index];
        let next_offset = chars
            .get(index + 1)
            .map_or(source.len(), |(position, _)| *position);
        if in_line_comment {
            if ch == '\n' {
                in_line_comment = false;
                if depth == 0 {
                    last_complete = next_offset;
                }
            }
            index += 1;
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        match ch {
            '"' => in_string = true,
            '/' if chars.get(index + 1).is_some_and(|(_, next)| *next == '/') => {
                in_line_comment = true;
                index += 1;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = (depth - 1).max(0),
            '\n' if depth == 0 => last_complete = next_offset,
            _ => {}
        }
        let _ = offset;
        index += 1;
    }
    last_complete
}

/// Parse only the statements that are already complete in a streaming buffer.
/// Returns the statements and the byte length consumed.
pub fn parse_complete(source: &str) -> (Vec<Statement>, usize, Option<ParseError>) {
    let cut = complete_prefix_len(source);
    if cut == 0 {
        return (Vec::new(), 0, None);
    }
    match parse(&source[..cut]) {
        Ok(program) => (program.statements, cut, None),
        Err(error) => (Vec::new(), cut, Some(error)),
    }
}
