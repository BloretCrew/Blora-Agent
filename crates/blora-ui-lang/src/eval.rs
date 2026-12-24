// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! A bounded interpreter for Blora UI programs.
//!
//! The evaluator never touches the host: built-ins are pure computations and
//! actions only describe what a client may do locally. Every loop, list and
//! string has a ceiling, and evaluation stops with an error once the step
//! budget is spent.

use std::collections::HashMap;

use chrono::{Datelike, Duration, NaiveDate, Weekday};

use crate::ast::{BinOp, Expr, Program, StmtName, UnOp};
use crate::registry;
use crate::value::{ActionStep, Node, Value};

/// Ceilings applied while evaluating one program.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub max_steps: usize,
    pub max_list: usize,
    pub max_string: usize,
    pub max_depth: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_steps: 200_000,
            max_list: 500,
            max_string: 8_000,
            max_depth: 64,
        }
    }
}

/// Evaluation failed; the message is safe to show to the model or a user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalError {
    pub message: String,
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EvalError {}

fn fail<T>(message: impl Into<String>) -> Result<T, EvalError> {
    Err(EvalError {
        message: message.into(),
    })
}

/// Mutable `$variable` state, keyed by variable name (without the `$`).
pub type State = HashMap<String, Value>;

/// The result of evaluating a program.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub root: Option<Value>,
    pub state: State,
    /// Statement values by name, for tests and diagnostics.
    pub values: HashMap<String, Value>,
}

/// Evaluate a program from scratch, applying `$variable` defaults.
pub fn evaluate(program: &Program, initial: &State, seed: u64) -> Result<Output, EvalError> {
    evaluate_with_budget(program, initial, seed, Budget::default())
}

/// Evaluate a program starting from the defaults and then overlaying `state`.
///
/// A fresh statement list is used for `values`, so this is the entry point for
/// rendering an existing state (saved values, replay).
pub fn evaluate_with_state(
    program: &Program,
    state: &State,
    seed: u64,
) -> Result<Output, EvalError> {
    evaluate_with_budget(program, state, seed, Budget::default())
}

/// Evaluate a program with an explicit budget and a seed for the random
/// built-ins (so fallback text stays deterministic).
pub fn evaluate_with_budget(
    program: &Program,
    initial: &State,
    seed: u64,
    budget: Budget,
) -> Result<Output, EvalError> {
    let mut context = Context {
        budget,
        steps: 0,
        rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        state: initial.clone(),
        values: HashMap::new(),
        depth: 0,
    };
    let mut root = None;
    for statement in &program.statements {
        match &statement.name {
            StmtName::Var(name) => {
                if !context.state.contains_key(name) {
                    let value = context.eval(&statement.expr, &HashMap::new())?;
                    if matches!(value, Value::Node(_) | Value::Action(_)) {
                        return fail(format!(
                            "${name} defaults must be literals, not components or actions"
                        ));
                    }
                    context.state.insert(name.clone(), value);
                }
            }
            StmtName::Id(name) => {
                let value = context.eval(&statement.expr, &HashMap::new())?;
                if name == "root" {
                    root = Some(value.clone());
                }
                context.values.insert(name.clone(), value);
            }
        }
    }
    Ok(Output {
        root,
        state: context.state,
        values: context.values,
    })
}

struct Context {
    budget: Budget,
    steps: usize,
    rng: u64,
    state: State,
    values: HashMap<String, Value>,
    depth: usize,
}

impl Context {
    fn tick(&mut self) -> Result<(), EvalError> {
        self.steps += 1;
        if self.steps > self.budget.max_steps {
            return fail("the interface does too much work and was stopped");
        }
        Ok(())
    }

    fn next_random(&mut self) -> f64 {
        // xorshift64*, deterministic for a given seed.
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        let value = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (value >> 11) as f64 / (1u64 << 53) as f64
    }

    fn eval(
        &mut self,
        expr: &Expr,
        loop_vars: &HashMap<String, Value>,
    ) -> Result<Value, EvalError> {
        self.tick()?;
        self.depth += 1;
        if self.depth > self.budget.max_depth {
            return fail("the interface nests expressions too deeply");
        }
        let result = self.eval_inner(expr, loop_vars);
        self.depth -= 1;
        result
    }

    fn eval_inner(
        &mut self,
        expr: &Expr,
        loop_vars: &HashMap<String, Value>,
    ) -> Result<Value, EvalError> {
        match expr {
            Expr::Null => Ok(Value::Null),
            Expr::Bool(value) => Ok(Value::Bool(*value)),
            Expr::Num(value) => Ok(Value::Num(*value)),
            Expr::Str(value) => Ok(Value::Str(value.clone())),
            Expr::Var(name) => Ok(self.state.get(name).cloned().unwrap_or(Value::Null)),
            Expr::Ident(name) => {
                if let Some(value) = loop_vars.get(name) {
                    return Ok(value.clone());
                }
                self.values.get(name).cloned().ok_or_else(|| EvalError {
                    message: format!("`{name}` is used before it is defined"),
                })
            }
            Expr::List(items) => {
                if items.len() > self.budget.max_list {
                    return fail("a list has too many items");
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.eval(item, loop_vars)?);
                }
                Ok(Value::List(out))
            }
            Expr::Obj(fields) => {
                let mut out = Vec::with_capacity(fields.len());
                for (key, value) in fields {
                    out.push((key.clone(), self.eval(value, loop_vars)?));
                }
                Ok(Value::Obj(out))
            }
            Expr::Member(base, field) => {
                let base = self.eval(base, loop_vars)?;
                Ok(match base {
                    Value::Obj(fields) => fields
                        .into_iter()
                        .find(|(key, _)| key == field)
                        .map(|(_, value)| value)
                        .unwrap_or(Value::Null),
                    Value::List(items) => Value::List(
                        items
                            .into_iter()
                            .map(|item| match item {
                                Value::Obj(fields) => fields
                                    .into_iter()
                                    .find(|(key, _)| key == field)
                                    .map(|(_, value)| value)
                                    .unwrap_or(Value::Null),
                                _ => Value::Null,
                            })
                            .collect(),
                    ),
                    _ => Value::Null,
                })
            }
            Expr::Index(base, index) => {
                let base = self.eval(base, loop_vars)?;
                let index = self.eval(index, loop_vars)?;
                Ok(match (&base, &index) {
                    (Value::List(items), Value::Num(number)) => {
                        let idx = *number as i64;
                        let len = items.len() as i64;
                        let resolved = if idx < 0 { len + idx } else { idx };
                        if resolved < 0 || resolved >= len {
                            Value::Null
                        } else {
                            items[resolved as usize].clone()
                        }
                    }
                    (Value::Str(text), Value::Num(number)) => {
                        let chars: Vec<char> = text.chars().collect();
                        let idx = *number as i64;
                        let len = chars.len() as i64;
                        let resolved = if idx < 0 { len + idx } else { idx };
                        if resolved < 0 || resolved >= len {
                            Value::Null
                        } else {
                            Value::Str(chars[resolved as usize].to_string())
                        }
                    }
                    (Value::Obj(fields), Value::Str(key)) => fields
                        .iter()
                        .find(|(name, _)| name == key)
                        .map(|(_, value)| value.clone())
                        .unwrap_or(Value::Null),
                    _ => Value::Null,
                })
            }
            Expr::Unary(op, inner) => {
                let value = self.eval(inner, loop_vars)?;
                Ok(match op {
                    UnOp::Not => Value::Bool(!value.truthy()),
                    UnOp::Neg => Value::Num(-value.as_num().unwrap_or(0.0)),
                })
            }
            Expr::Binary(op, left, right) => self.eval_binary(*op, left, right, loop_vars),
            Expr::Ternary(condition, then_branch, else_branch) => {
                let condition = self.eval(condition, loop_vars)?;
                if condition.truthy() {
                    self.eval(then_branch, loop_vars)
                } else {
                    self.eval(else_branch, loop_vars)
                }
            }
            Expr::Func(name, args) => self.eval_function(name, args, loop_vars),
            Expr::Call(name, args) => self.eval_call(name, args, loop_vars),
        }
    }

    fn eval_binary(
        &mut self,
        op: BinOp,
        left: &Expr,
        right: &Expr,
        loop_vars: &HashMap<String, Value>,
    ) -> Result<Value, EvalError> {
        match op {
            BinOp::And => {
                let left = self.eval(left, loop_vars)?;
                if !left.truthy() {
                    return Ok(Value::Bool(false));
                }
                let right = self.eval(right, loop_vars)?;
                return Ok(Value::Bool(right.truthy()));
            }
            BinOp::Or => {
                let left = self.eval(left, loop_vars)?;
                if left.truthy() {
                    return Ok(Value::Bool(true));
                }
                let right = self.eval(right, loop_vars)?;
                return Ok(Value::Bool(right.truthy()));
            }
            _ => {}
        }
        let left = self.eval(left, loop_vars)?;
        let right = self.eval(right, loop_vars)?;
        Ok(match op {
            BinOp::Add => match (&left, &right) {
                (Value::Str(a), b) => Value::Str(format!("{a}{}", b.display())),
                (a, Value::Str(b)) => Value::Str(format!("{}{b}", a.display())),
                (Value::List(a), Value::List(b)) => {
                    let mut joined = a.clone();
                    joined.extend(b.iter().cloned());
                    Value::List(joined)
                }
                _ => Value::Num(left.as_num().unwrap_or(0.0) + right.as_num().unwrap_or(0.0)),
            },
            BinOp::Sub => Value::Num(left.as_num().unwrap_or(0.0) - right.as_num().unwrap_or(0.0)),
            BinOp::Mul => Value::Num(left.as_num().unwrap_or(0.0) * right.as_num().unwrap_or(0.0)),
            BinOp::Div => {
                let divisor = right.as_num().unwrap_or(0.0);
                if divisor == 0.0 {
                    Value::Null
                } else {
                    Value::Num(left.as_num().unwrap_or(0.0) / divisor)
                }
            }
            BinOp::Rem => {
                let divisor = right.as_num().unwrap_or(0.0);
                if divisor == 0.0 {
                    Value::Null
                } else {
                    Value::Num(left.as_num().unwrap_or(0.0) % divisor)
                }
            }
            BinOp::Eq => Value::Bool(left.equals(&right)),
            BinOp::Ne => Value::Bool(!left.equals(&right)),
            BinOp::Gt => compare(&left, &right, |a, b| a > b),
            BinOp::Lt => compare(&left, &right, |a, b| a < b),
            BinOp::Ge => compare(&left, &right, |a, b| a >= b),
            BinOp::Le => compare(&left, &right, |a, b| a <= b),
            BinOp::And | BinOp::Or => unreachable!("handled above"),
        })
    }

    fn eval_call(
        &mut self,
        name: &str,
        args: &[Expr],
        loop_vars: &HashMap<String, Value>,
    ) -> Result<Value, EvalError> {
        if registry::is_action(name) {
            let step = self.eval_action(name, args, loop_vars)?;
            return Ok(Value::Action(vec![step]));
        }
        if name == "Action" {
            let Some(Expr::List(steps)) = args.first() else {
                return fail("Action([...]) takes a list of @steps");
            };
            let mut out = Vec::new();
            for step in steps {
                let value = self.eval(step, loop_vars)?;
                match value {
                    Value::Action(mut steps) => out.append(&mut steps),
                    other => {
                        return fail(format!(
                            "Action([...]) expects @steps, found {}",
                            other.display()
                        ));
                    }
                }
            }
            return Ok(Value::Action(out));
        }
        let spec = registry::component(name);
        let binding = spec.filter(|spec| spec.is_input).and_then(|_| {
            args.first().and_then(|first| match first {
                Expr::Var(var) => Some(var.clone()),
                _ => None,
            })
        });
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push(self.eval(arg, loop_vars)?);
        }
        Ok(Value::Node(Node {
            name: name.to_owned(),
            args: values,
            binding,
        }))
    }

    fn eval_action(
        &mut self,
        name: &str,
        args: &[Expr],
        loop_vars: &HashMap<String, Value>,
    ) -> Result<ActionStep, EvalError> {
        match name {
            "Set" => {
                let Some(Expr::Var(var)) = args.first() else {
                    return fail("@Set($var, value) needs a $variable as its first argument");
                };
                let Some(value_expr) = args.get(1) else {
                    return fail("@Set($var, value) needs a value");
                };
                let value = self.eval(value_expr, loop_vars)?;
                Ok(ActionStep::Set {
                    var: var.clone(),
                    value,
                })
            }
            "Reset" => {
                let var = match args.first() {
                    None => None,
                    Some(Expr::Var(var)) => Some(var.clone()),
                    Some(_) => return fail("@Reset() takes no argument or one $variable"),
                };
                Ok(ActionStep::Reset { var })
            }
            "ToAssistant" => {
                let Some(message) = args.first() else {
                    return fail("@ToAssistant(message) needs a message");
                };
                let message = self.eval(message, loop_vars)?.display();
                Ok(ActionStep::ToAssistant { message })
            }
            "OpenUrl" => {
                let Some(url) = args.first() else {
                    return fail("@OpenUrl(url) needs a URL");
                };
                let url = self.eval(url, loop_vars)?.display();
                if !(url.starts_with("https://")
                    || url.starts_with("http://")
                    || url.starts_with("mailto:"))
                {
                    return fail("@OpenUrl only accepts http(s) or mailto URLs");
                }
                Ok(ActionStep::OpenUrl { url })
            }
            "CopyToClipboard" => {
                let Some(text) = args.first() else {
                    return fail("@CopyToClipboard(text) needs text");
                };
                let text = self.eval(text, loop_vars)?.display();
                Ok(ActionStep::CopyToClipboard { text })
            }
            other => fail(format!("@{other} is not an action")),
        }
    }

    fn eval_function(
        &mut self,
        name: &str,
        arg_exprs: &[Expr],
        loop_vars: &HashMap<String, Value>,
    ) -> Result<Value, EvalError> {
        if registry::is_action(name) {
            let step = self.eval_action(name, arg_exprs, loop_vars)?;
            return Ok(Value::Action(vec![step]));
        }
        // @Each and the date-independent random helpers need raw expressions.
        match name {
            "Each" => {
                let list = self.eval_arg(arg_exprs, 0, loop_vars)?;
                let var_name = self.eval_arg(arg_exprs, 1, loop_vars)?.display();
                let Some(template) = arg_exprs.get(2) else {
                    return fail("@Each(array, varName, template) needs a template");
                };
                let Value::List(items) = list else {
                    return fail("@Each expects a list as its first argument");
                };
                if items.len() > self.budget.max_list {
                    return fail("@Each produced too many items");
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let mut scoped = loop_vars.clone();
                    scoped.insert(var_name.clone(), item);
                    out.push(self.eval(template, &scoped)?);
                }
                return Ok(Value::List(out));
            }
            "Random" | "Pick" | "Shuffle" => {
                return self.eval_random(name, arg_exprs, loop_vars);
            }
            _ => {}
        }
        let mut args = Vec::with_capacity(arg_exprs.len());
        for expr in arg_exprs {
            args.push(self.eval(expr, loop_vars)?);
        }
        self.call_builtin(name, &args)
    }

    fn eval_arg(
        &mut self,
        args: &[Expr],
        index: usize,
        loop_vars: &HashMap<String, Value>,
    ) -> Result<Value, EvalError> {
        match args.get(index) {
            Some(expr) => self.eval(expr, loop_vars),
            None => Ok(Value::Null),
        }
    }

    fn eval_random(
        &mut self,
        name: &str,
        arg_exprs: &[Expr],
        loop_vars: &HashMap<String, Value>,
    ) -> Result<Value, EvalError> {
        let mut args = Vec::new();
        for expr in arg_exprs {
            args.push(self.eval(expr, loop_vars)?);
        }
        Ok(match name {
            "Random" => {
                let roll = self.next_random();
                match args.as_slice() {
                    [] => Value::Num(roll),
                    [max] => Value::Num(roll * max.as_num().unwrap_or(1.0)),
                    [min, max] => {
                        let lo = min.as_num().unwrap_or(0.0);
                        let hi = max.as_num().unwrap_or(1.0);
                        Value::Num(lo + roll * (hi - lo))
                    }
                    _ => Value::Null,
                }
            }
            "Pick" => match args.first() {
                Some(Value::List(items)) if !items.is_empty() => {
                    let index = (self.next_random() * items.len() as f64) as usize;
                    items[index.min(items.len() - 1)].clone()
                }
                _ => Value::Null,
            },
            "Shuffle" => match args.first() {
                Some(Value::List(items)) => {
                    let mut out = items.clone();
                    for index in (1..out.len()).rev() {
                        let pick = (self.next_random() * (index + 1) as f64) as usize;
                        out.swap(index, pick.min(index));
                    }
                    Value::List(out)
                }
                _ => Value::List(Vec::new()),
            },
            _ => Value::Null,
        })
    }

    fn check_list_len(&self, len: usize) -> Result<(), EvalError> {
        if len > self.budget.max_list {
            return fail("a list has too many items");
        }
        Ok(())
    }

    fn string_guard(&self, text: String) -> Result<Value, EvalError> {
        if text.chars().count() > self.budget.max_string {
            return fail("a text value is too long");
        }
        Ok(Value::Str(text))
    }

    #[allow(clippy::too_many_lines)]
    fn call_builtin(&mut self, name: &str, args: &[Value]) -> Result<Value, EvalError> {
        let num = |index: usize| args.get(index).and_then(Value::as_num).unwrap_or(0.0);
        let text = |index: usize| args.get(index).map(Value::display).unwrap_or_default();
        let array = |index: usize| -> Vec<Value> {
            match args.get(index) {
                Some(Value::List(items)) => items.clone(),
                _ => Vec::new(),
            }
        };
        let numbers = |index: usize| -> Vec<f64> {
            match args.get(index) {
                Some(Value::List(items)) => items.iter().filter_map(Value::as_num).collect(),
                _ => Vec::new(),
            }
        };
        match name {
            "Count" => Ok(Value::Num(match args.first() {
                Some(Value::List(items)) => items.len() as f64,
                Some(Value::Str(value)) => value.chars().count() as f64,
                _ => 0.0,
            })),
            "First" => Ok(array(0).into_iter().next().unwrap_or(Value::Null)),
            "Last" => Ok(array(0).into_iter().last().unwrap_or(Value::Null)),
            "Sum" => Ok(Value::Num(numbers(0).iter().sum())),
            "Avg" => {
                let values = numbers(0);
                if values.is_empty() {
                    Ok(Value::Null)
                } else {
                    Ok(Value::Num(values.iter().sum::<f64>() / values.len() as f64))
                }
            }
            "Min" | "Max" => {
                let values: Vec<f64> = if args.len() == 1 && matches!(args[0], Value::List(_)) {
                    numbers(0)
                } else {
                    args.iter().filter_map(Value::as_num).collect()
                };
                if values.is_empty() {
                    return Ok(Value::Null);
                }
                let picked = if name == "Min" {
                    values.into_iter().fold(f64::INFINITY, f64::min)
                } else {
                    values.into_iter().fold(f64::NEG_INFINITY, f64::max)
                };
                Ok(Value::Num(picked))
            }
            "Sort" => {
                let field = text(1);
                let descending = text(2) == "desc";
                let mut rows = array(0);
                rows.sort_by(|a, b| {
                    let left = a.get(&field);
                    let right = b.get(&field);
                    let ordering = compare_values(&left, &right);
                    if descending {
                        ordering.reverse()
                    } else {
                        ordering
                    }
                });
                Ok(Value::List(rows))
            }
            "Filter" => {
                let field = text(1);
                let operator = text(2);
                let target = args.get(3).cloned().unwrap_or(Value::Null);
                let rows: Vec<Value> = array(0)
                    .into_iter()
                    .filter(|row| matches_filter(&row.get(&field), &operator, &target))
                    .collect();
                Ok(Value::List(rows))
            }
            "Round" => Ok(Value::Num(round_to(num(0), num(1).max(0.0) as i32))),
            "Abs" => Ok(Value::Num(num(0).abs())),
            "Floor" => Ok(Value::Num(num(0).floor())),
            "Ceil" => Ok(Value::Num(num(0).ceil())),
            "Append" => {
                let mut items = array(0);
                items.push(args.get(1).cloned().unwrap_or(Value::Null));
                self.check_list_len(items.len())?;
                Ok(Value::List(items))
            }
            "Prepend" => {
                let mut items = array(0);
                items.insert(0, args.get(1).cloned().unwrap_or(Value::Null));
                self.check_list_len(items.len())?;
                Ok(Value::List(items))
            }
            "Concat" => {
                let mut items = array(0);
                items.extend(array(1));
                self.check_list_len(items.len())?;
                Ok(Value::List(items))
            }
            "Remove" => {
                let field = text(1);
                let target = args.get(2).cloned().unwrap_or(Value::Null);
                let items: Vec<Value> = array(0)
                    .into_iter()
                    .filter(|item| {
                        let candidate = if field.is_empty() {
                            item.clone()
                        } else {
                            item.get(&field)
                        };
                        !candidate.equals(&target)
                    })
                    .collect();
                Ok(Value::List(items))
            }
            "RemoveAt" => {
                let mut items = array(0);
                let len = items.len() as i64;
                let index = num(1) as i64;
                let resolved = if index < 0 { len + index } else { index };
                if resolved >= 0 && resolved < len {
                    items.remove(resolved as usize);
                }
                Ok(Value::List(items))
            }
            "Update" => {
                let field = text(1);
                let target = args.get(2).cloned().unwrap_or(Value::Null);
                let set_field = text(3);
                let set_value = args.get(4).cloned().unwrap_or(Value::Null);
                let items: Vec<Value> = array(0)
                    .into_iter()
                    .map(|item| {
                        if item.get(&field).equals(&target) {
                            match item {
                                Value::Obj(mut fields) => {
                                    if let Some(slot) =
                                        fields.iter_mut().find(|(key, _)| *key == set_field)
                                    {
                                        slot.1 = set_value.clone();
                                    } else {
                                        fields.push((set_field.clone(), set_value.clone()));
                                    }
                                    Value::Obj(fields)
                                }
                                other => other,
                            }
                        } else {
                            item
                        }
                    })
                    .collect();
                Ok(Value::List(items))
            }
            "Toggle" => {
                let mut items = array(0);
                let target = args.get(1).cloned().unwrap_or(Value::Null);
                if let Some(position) = items.iter().position(|item| item.equals(&target)) {
                    items.remove(position);
                } else {
                    items.push(target);
                    self.check_list_len(items.len())?;
                }
                Ok(Value::List(items))
            }
            "Includes" => match args.first() {
                Some(Value::List(items)) => {
                    let target = args.get(1).cloned().unwrap_or(Value::Null);
                    Ok(Value::Bool(items.iter().any(|item| item.equals(&target))))
                }
                Some(Value::Str(haystack)) => {
                    let needle = text(1);
                    Ok(Value::Bool(haystack.contains(&needle)))
                }
                _ => Ok(Value::Bool(false)),
            },
            "Find" => {
                let field = text(1);
                let target = args.get(2).cloned().unwrap_or(Value::Null);
                Ok(array(0)
                    .into_iter()
                    .find(|item| item.get(&field).equals(&target))
                    .unwrap_or(Value::Null))
            }
            "IndexOf" => {
                let target = args.get(1).cloned().unwrap_or(Value::Null);
                let index = array(0)
                    .iter()
                    .position(|item| item.equals(&target))
                    .map_or(-1.0, |position| position as f64);
                Ok(Value::Num(index))
            }
            "Take" => {
                let items = array(0);
                let count = num(1) as i64;
                let picked = if count < 0 {
                    let start = (items.len() as i64 + count).max(0) as usize;
                    items[start..].to_vec()
                } else {
                    items.into_iter().take(count.max(0) as usize).collect()
                };
                Ok(Value::List(picked))
            }
            "Slice" => match args.first() {
                Some(Value::Str(value)) => {
                    let chars: Vec<char> = value.chars().collect();
                    let (start, end) =
                        slice_bounds(chars.len(), num(1), args.get(2).and_then(Value::as_num));
                    Ok(Value::Str(chars[start..end].iter().collect()))
                }
                _ => {
                    let items = array(0);
                    let (start, end) =
                        slice_bounds(items.len(), num(1), args.get(2).and_then(Value::as_num));
                    Ok(Value::List(items[start..end].to_vec()))
                }
            },
            "Unique" => {
                let mut out: Vec<Value> = Vec::new();
                for item in array(0) {
                    if !out.iter().any(|seen| seen.equals(&item)) {
                        out.push(item);
                    }
                }
                Ok(Value::List(out))
            }
            "Reverse" => {
                let mut items = array(0);
                items.reverse();
                Ok(Value::List(items))
            }
            "Range" => {
                let start = num(0);
                let end = num(1);
                let step = args.get(2).and_then(Value::as_num).unwrap_or(1.0);
                if step == 0.0 || !start.is_finite() || !end.is_finite() || !step.is_finite() {
                    return Ok(Value::List(Vec::new()));
                }
                let mut out = Vec::new();
                let mut current = start;
                let mut guard = 0usize;
                while (step > 0.0 && current < end) || (step < 0.0 && current > end) {
                    guard += 1;
                    if guard > self.budget.max_list {
                        return fail("@Range produced too many numbers");
                    }
                    out.push(Value::Num(current));
                    current += step;
                }
                Ok(Value::List(out))
            }
            "Flatten" => {
                // @Flatten(list) flattens one level; @Flatten(rows, "field")
                // concatenates a list field from every row.
                if let Some(field) = args.get(1).and_then(Value::as_str) {
                    let mut out = Vec::new();
                    for row in array(0) {
                        if let Value::List(items) = row.get(field) {
                            out.extend(items);
                        }
                    }
                    self.check_list_len(out.len())?;
                    Ok(Value::List(out))
                } else {
                    let mut out = Vec::new();
                    for item in array(0) {
                        match item {
                            Value::List(inner) => out.extend(inner),
                            other => out.push(other),
                        }
                    }
                    self.check_list_len(out.len())?;
                    Ok(Value::List(out))
                }
            }
            "Chunk" => {
                let size = (num(1) as usize).max(1);
                let items = array(0);
                Ok(Value::List(
                    items
                        .chunks(size)
                        .map(|chunk| Value::List(chunk.to_vec()))
                        .collect(),
                ))
            }
            "GroupBy" => {
                let field = text(1);
                let rows = array(0);
                let mut groups: Vec<(Value, Vec<Value>)> = Vec::new();
                for row in rows {
                    let key = row.get(&field);
                    if let Some((_, items)) = groups.iter_mut().find(|(seen, _)| seen.equals(&key))
                    {
                        items.push(row);
                    } else {
                        self.check_list_len(groups.len() + 1)?;
                        groups.push((key, vec![row]));
                    }
                }
                Ok(Value::List(
                    groups
                        .into_iter()
                        .map(|(key, items)| {
                            Value::Obj(vec![
                                ("key".to_owned(), key),
                                ("count".to_owned(), Value::Num(items.len() as f64)),
                                ("items".to_owned(), Value::List(items)),
                            ])
                        })
                        .collect(),
                ))
            }
            "Pivot" => {
                let key_field = text(1);
                let value_field = text(2);
                let rows = array(0);
                let mut groups: Vec<(Value, f64)> = Vec::new();
                for row in rows {
                    let key = row.get(&key_field);
                    let value = row.get(&value_field).as_num().unwrap_or(0.0);
                    if let Some((_, total)) = groups.iter_mut().find(|(seen, _)| seen.equals(&key))
                    {
                        *total += value;
                    } else {
                        self.check_list_len(groups.len() + 1)?;
                        groups.push((key, value));
                    }
                }
                Ok(Value::List(
                    groups
                        .into_iter()
                        .map(|(key, total)| {
                            Value::Obj(vec![
                                ("key".to_owned(), key),
                                ("value".to_owned(), Value::Num(total)),
                            ])
                        })
                        .collect(),
                ))
            }
            "Top" => {
                let rows = array(0);
                let field = text(1);
                let count = args.get(2).and_then(Value::as_num).unwrap_or(5.0).max(0.0) as usize;
                let mut rows = rows;
                rows.sort_by(|a, b| compare_values(&b.get(&field), &a.get(&field)));
                rows.truncate(count);
                Ok(Value::List(rows))
            }
            "Between" => {
                let field = text(1);
                let low = num(2);
                let high = args.get(3).and_then(Value::as_num).unwrap_or(f64::INFINITY);
                let rows: Vec<Value> = array(0)
                    .into_iter()
                    .filter(|row| {
                        row.get(&field)
                            .as_num()
                            .is_some_and(|value| value >= low && value <= high)
                    })
                    .collect();
                Ok(Value::List(rows))
            }
            "Cumulative" => {
                let field = text(1);
                let mut total = 0.0;
                let mut out = Vec::new();
                for row in array(0) {
                    total += row.get(&field).as_num().unwrap_or(0.0);
                    out.push(Value::Num(total));
                }
                Ok(Value::List(out))
            }
            "Stats" => {
                let field = text(1);
                let values: Vec<f64> = array(0)
                    .iter()
                    .filter_map(|row| row.get(&field).as_num())
                    .collect();
                let count = values.len() as f64;
                let sum: f64 = values.iter().sum();
                let min = values.iter().copied().fold(f64::INFINITY, f64::min);
                let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                Ok(Value::Obj(vec![
                    ("count".to_owned(), Value::Num(count)),
                    ("sum".to_owned(), Value::Num(sum)),
                    (
                        "avg".to_owned(),
                        if count == 0.0 {
                            Value::Null
                        } else {
                            Value::Num(sum / count)
                        },
                    ),
                    (
                        "min".to_owned(),
                        if values.is_empty() {
                            Value::Null
                        } else {
                            Value::Num(min)
                        },
                    ),
                    (
                        "max".to_owned(),
                        if values.is_empty() {
                            Value::Null
                        } else {
                            Value::Num(max)
                        },
                    ),
                ]))
            }
            "Pow" => Ok(Value::Num(num(0).powf(num(1)))),
            "Sin" => Ok(Value::Num(num(0).to_radians().sin())),
            "Cos" => Ok(Value::Num(num(0).to_radians().cos())),
            "Tan" => Ok(Value::Num(num(0).to_radians().tan())),
            "Pi" => Ok(Value::Num(std::f64::consts::PI)),
            "Degrees" => Ok(Value::Num(num(0).to_degrees())),
            "Radians" => Ok(Value::Num(num(0).to_radians())),
            "Sqrt" => Ok(Value::Num(num(0).max(0.0).sqrt())),
            "Mod" => {
                let divisor = num(1);
                if divisor == 0.0 {
                    Ok(Value::Null)
                } else {
                    Ok(Value::Num(num(0) % divisor))
                }
            }
            "Clamp" => {
                let value = num(0);
                let low = num(1);
                let high = num(2);
                Ok(Value::Num(value.clamp(low.min(high), low.max(high))))
            }
            "Percent" => {
                let total = num(1);
                if total == 0.0 {
                    Ok(Value::Num(0.0))
                } else {
                    Ok(Value::Num(num(0) / total))
                }
            }
            "Default" => {
                let value = args.first().cloned().unwrap_or(Value::Null);
                let empty = match &value {
                    Value::Null => true,
                    Value::Str(text) => text.is_empty(),
                    Value::Num(number) => number.is_nan(),
                    _ => false,
                };
                if empty {
                    Ok(args.get(1).cloned().unwrap_or(Value::Null))
                } else {
                    Ok(value)
                }
            }
            "Join" => {
                let separator = text(1);
                let joined = array(0)
                    .iter()
                    .map(Value::display)
                    .collect::<Vec<_>>()
                    .join(&separator);
                self.string_guard(joined)
            }
            "Split" => {
                let input = text(0);
                let separator = text(1);
                let parts: Vec<Value> = if separator.is_empty() {
                    input.chars().map(|ch| Value::Str(ch.to_string())).collect()
                } else {
                    input
                        .split(&separator)
                        .map(|part| Value::Str(part.to_owned()))
                        .collect()
                };
                self.check_list_len(parts.len())?;
                Ok(Value::List(parts))
            }
            "Replace" => self.string_guard(text(0).replace(&text(1), &text(2))),
            "Capitalize" => {
                let input = text(0);
                let mut chars = input.chars();
                let output = match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                };
                self.string_guard(output)
            }
            "Plural" => {
                let count = num(0);
                let singular = text(1);
                let plural = args
                    .get(2)
                    .map(Value::display)
                    .unwrap_or_else(|| format!("{singular}s"));
                let noun = if (count - 1.0).abs() < f64::EPSILON {
                    singular
                } else {
                    plural
                };
                self.string_guard(format!("{} {noun}", format_number(count)))
            }
            "Format" => Ok(Value::Str(format_value(num(0), &text(1)))),
            "UpperCase" => self.string_guard(text(0).to_uppercase()),
            "LowerCase" => self.string_guard(text(0).to_lowercase()),
            "Today" => Ok(Value::Str(
                chrono::Local::now()
                    .date_naive()
                    .format("%Y-%m-%d")
                    .to_string(),
            )),
            "FormatDate" => {
                let style = args.get(1).map(Value::display).unwrap_or_default();
                match parse_date(&text(0)) {
                    Some(date) => Ok(Value::Str(format_date(date, &style))),
                    None => Ok(Value::Str(text(0))),
                }
            }
            "AddDays" => match parse_date(&text(0)) {
                Some(date) => Ok(Value::Str(
                    (date + Duration::days(num(1) as i64))
                        .format("%Y-%m-%d")
                        .to_string(),
                )),
                None => Ok(Value::Null),
            },
            "AddMonths" => match parse_date(&text(0)) {
                Some(date) => Ok(Value::Str(
                    add_months(date, num(1) as i32)
                        .format("%Y-%m-%d")
                        .to_string(),
                )),
                None => Ok(Value::Null),
            },
            "DaysBetween" => match (parse_date(&text(0)), parse_date(&text(1))) {
                (Some(a), Some(b)) => Ok(Value::Num((b - a).num_days() as f64)),
                _ => Ok(Value::Null),
            },
            "StartOf" => match parse_date(&text(0)) {
                Some(date) => {
                    let start = match text(1).as_str() {
                        "week" => {
                            date - Duration::days(date.weekday().num_days_from_monday() as i64)
                        }
                        "month" => date.with_day(1).unwrap_or(date),
                        _ => date,
                    };
                    Ok(Value::Str(start.format("%Y-%m-%d").to_string()))
                }
                None => Ok(Value::Null),
            },
            other => fail(format!("@{other} is not a built-in function")),
        }
    }
}

fn compare(left: &Value, right: &Value, predicate: fn(f64, f64) -> bool) -> Value {
    match (left.as_num(), right.as_num()) {
        (Some(a), Some(b)) => Value::Bool(predicate(a, b)),
        _ => Value::Bool(false),
    }
}

fn compare_values(left: &Value, right: &Value) -> std::cmp::Ordering {
    match (left, right) {
        (Value::Num(a), Value::Num(b)) => a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal),
        (Value::Str(a), Value::Str(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        _ => std::cmp::Ordering::Equal,
    }
}

fn matches_filter(value: &Value, operator: &str, target: &Value) -> bool {
    match operator {
        "==" => value.equals(target),
        "!=" => !value.equals(target),
        ">" | "<" | ">=" | "<=" => {
            let (Some(a), Some(b)) = (value.as_num(), target.as_num()) else {
                return false;
            };
            match operator {
                ">" => a > b,
                "<" => a < b,
                ">=" => a >= b,
                _ => a <= b,
            }
        }
        "contains" => match value {
            Value::Str(haystack) => haystack.contains(&target.display()),
            Value::List(items) => items.iter().any(|item| item.equals(target)),
            _ => false,
        },
        _ => false,
    }
}

fn slice_bounds(len: usize, start: f64, end: Option<f64>) -> (usize, usize) {
    let len_i = len as i64;
    let resolve = |value: i64| -> usize {
        let resolved = if value < 0 { len_i + value } else { value };
        resolved.clamp(0, len_i) as usize
    };
    let begin = resolve(start as i64);
    let finish = end.map_or(len, |value| resolve(value as i64)).max(begin);
    (begin.min(len), finish.min(len))
}

fn round_to(value: f64, decimals: i32) -> f64 {
    let factor = 10f64.powi(decimals.clamp(0, 10));
    (value * factor).round() / factor
}

/// Format a number the way expressions and fallback text show it.
#[must_use]
pub fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        let rounded = round_to(value, 4);
        let mut text = format!("{rounded}");
        if let Some((_, fraction)) = text.split_once('.') {
            let trimmed = fraction.trim_end_matches('0').len();
            let keep = trimmed.max(2);
            if let Some(point) = text.find('.') {
                text.truncate(point + 1 + keep);
            }
        }
        text
    }
}

fn format_value(value: f64, style: &str) -> String {
    match style {
        "percent" => format!("{}%", format_number(round_to(value * 100.0, 1))),
        "currency" => format!("${}", group_digits(&format_number(round_to(value, 2)))),
        "compact" => {
            let absolute = value.abs();
            if absolute >= 1_000_000_000.0 {
                format!("{}B", format_number(round_to(value / 1_000_000_000.0, 1)))
            } else if absolute >= 1_000_000.0 {
                format!("{}M", format_number(round_to(value / 1_000_000.0, 1)))
            } else if absolute >= 1_000.0 {
                format!("{}K", format_number(round_to(value / 1_000.0, 1)))
            } else {
                format_number(value)
            }
        }
        _ => group_digits(&format_number(value)),
    }
}

fn group_digits(text: &str) -> String {
    let (sign, digits) = text
        .strip_prefix('-')
        .map_or(("", text), |rest| ("-", rest));
    let (whole, fraction) = digits
        .split_once('.')
        .map_or((digits, None), |(w, f)| (w, Some(f)));
    let mut grouped = String::new();
    for (index, ch) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    match fraction {
        Some(fraction) => format!("{sign}{grouped}.{fraction}"),
        None => format!("{sign}{grouped}"),
    }
}

fn parse_date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok()
}

fn add_months(date: NaiveDate, months: i32) -> NaiveDate {
    let total = date.year() * 12 + (date.month0() as i32) + months;
    let year = total.div_euclid(12);
    let month = total.rem_euclid(12) as u32 + 1;
    let last_day = if month == 12 {
        31
    } else {
        let next_first = NaiveDate::from_ymd_opt(year, month + 1, 1).unwrap_or(date);
        (next_first - Duration::days(1)).day()
    };
    NaiveDate::from_ymd_opt(year, month, date.day().min(last_day)).unwrap_or(date)
}

fn format_date(date: NaiveDate, style: &str) -> String {
    match style {
        "long" => format!("{}年{}月{}日", date.year(), date.month(), date.day()),
        "weekday" => format!(
            "{}月{}日 {}",
            date.month(),
            date.day(),
            weekday_label(date.weekday())
        ),
        "month" => format!("{}年{}月", date.year(), date.month()),
        "short" => format!("{}月{}日", date.month(), date.day()),
        _ => date.format("%Y-%m-%d").to_string(),
    }
}

fn weekday_label(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "星期一",
        Weekday::Tue => "星期二",
        Weekday::Wed => "星期三",
        Weekday::Thu => "星期四",
        Weekday::Fri => "星期五",
        Weekday::Sat => "星期六",
        Weekday::Sun => "星期日",
    }
}
