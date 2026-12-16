//! Runs upstream's `numeric.sql` / `numeric_big.sql` expected files through
//! a tiny SQL evaluator built on the types crate (no planner needed): a
//! statement's result rows or ERROR/DETAIL text must match `expected/*.out`.
//!
//! The evaluator covers what these files use: SELECT lists with operators,
//! casts and function calls; FROM over temp tables, `(VALUES ...)`, WITH
//! CTEs of VALUES and `generate_series`; WHERE; ORDER BY; plain aggregates;
//! CREATE TABLE / INSERT (with typmods) / DELETE / DROP. Statements it can't
//! evaluate (to_char, to_number, float width_bucket, `\d`, ...) are counted
//! as skipped; `SHOW_SKIPS=1` lists them.

use std::cmp::Ordering;
use std::collections::HashMap;

use types::*;

// ---------- values ----------

#[derive(Clone, Debug)]
enum V {
    Null,
    Bool(bool),
    Int(i64, u8), // value, width in bytes (2, 4, 8)
    F8(f64),
    F4(f32),
    Num(Vec<u8>),
    Text(String),
    Unknown(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum T {
    Bool,
    Int(u8),
    F8,
    F4,
    Num(i32),
    Text,
}

/// Evaluation failure: a real SQL error (compared) or "can't do this" (skip).
enum E {
    Sql(Box<PgError>),
    Skip(String),
}
impl From<PgError> for E {
    fn from(e: PgError) -> E {
        E::Sql(Box::new(e))
    }
}
type R<X> = std::result::Result<X, E>;
fn skip<X>(why: impl Into<String>) -> R<X> {
    Err(E::Skip(why.into()))
}

fn int_range(v: i64, w: u8) -> R<V> {
    let ok = match w {
        2 => i16::try_from(v).is_ok(),
        4 => i32::try_from(v).is_ok(),
        _ => true,
    };
    if !ok {
        let m = if w == 2 {
            "smallint out of range"
        } else {
            "integer out of range"
        };
        return Err(E::from(PgError::new(
            errors::Severity::Error,
            errors::sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            m,
            vec![],
        )));
    }
    Ok(V::Int(v, w))
}

fn out(v: &V) -> String {
    match v {
        V::Null => String::new(),
        V::Bool(b) => (if *b { "t" } else { "f" }).into(),
        V::Int(i, _) => i.to_string(),
        V::F8(f) => float8out(*f, 1),
        V::F4(f) => float4out(*f, 1),
        V::Num(n) => numeric_out(n),
        V::Text(s) | V::Unknown(s) => s.clone(),
    }
}

fn type_of(v: &V) -> Option<T> {
    Some(match v {
        V::Bool(_) => T::Bool,
        V::Int(_, w) => T::Int(*w),
        V::F8(_) => T::F8,
        V::F4(_) => T::F4,
        V::Num(_) => T::Num(-1),
        V::Text(_) => T::Text,
        V::Null | V::Unknown(_) => return None,
    })
}

/// Cast (explicit or implicit coercion) to `t`.
fn cast(v: V, t: T) -> R<V> {
    Ok(match (v, t) {
        (V::Null, _) => V::Null,
        (V::Unknown(s), t) | (V::Text(s), t) => match t {
            T::Text => V::Text(s),
            T::Bool => V::Bool(boolin(&s)?),
            T::Int(2) => V::Int(int2in(&s)? as i64, 2),
            T::Int(4) => V::Int(int4in(&s)? as i64, 4),
            T::Int(_) => V::Int(int8in(&s)?, 8),
            T::F8 => V::F8(float8in(&s)?),
            T::F4 => V::F4(float4in(&s)?),
            T::Num(m) => V::Num(numeric_in(&s, m)?),
        },
        (v, T::Text) => V::Text(out(&v)),
        (V::Num(n), T::Num(m)) => V::Num(numeric(&n, m)?),
        (V::Num(n), T::Int(2)) => V::Int(numeric_int2(&n)? as i64, 2),
        (V::Num(n), T::Int(4)) => V::Int(numeric_int4(&n)? as i64, 4),
        (V::Num(n), T::Int(_)) => V::Int(numeric_int8(&n)?, 8),
        (V::Num(n), T::F8) => V::F8(numeric_float8(&n)?),
        (V::Num(n), T::F4) => V::F4(numeric_float4(&n)?),
        (V::Int(i, _), T::Num(m)) => V::Num(numeric(&int8_numeric(i), m)?),
        (V::Int(i, _), T::Int(w)) => int_range(i, w)?,
        (V::Int(i, _), T::F8) => V::F8(i as f64),
        (V::Int(i, _), T::F4) => V::F4(i as f32),
        (V::F8(f), T::Num(m)) => V::Num(numeric(&float8_numeric(f)?, m)?),
        (V::F4(f), T::Num(m)) => V::Num(numeric(&float4_numeric(f)?, m)?),
        (V::F8(f), T::F8) => V::F8(f),
        (V::F4(f), T::F8) => V::F8(f as f64),
        (V::F8(f), T::F4) => V::F4(dtof(f)?),
        (V::F8(f), T::Int(w)) => int_range(dtoi8(f.round_ties_even())?, w)?,
        (v @ V::Bool(_), T::Bool) => v,
        (v, t) => return skip(format!("cast {v:?} to {t:?}")),
    })
}

/// Implicit-coercion rank in the numeric category.
fn rank(t: T) -> u8 {
    match t {
        T::Int(w) => w,
        T::Num(_) => 10,
        T::F4 => 11,
        T::F8 => 12,
        _ => 0,
    }
}

/// Common type for a binary operator (`select_common_type`-ish).
fn common(a: &V, b: &V) -> T {
    match (type_of(a), type_of(b)) {
        (None, None) => T::Text,
        (Some(t), None) | (None, Some(t)) => t,
        (Some(x), Some(y)) if x == y => x,
        (Some(T::Int(x)), Some(T::Int(y))) => T::Int(x.max(y)),
        (Some(x), Some(y)) => {
            if rank(x) >= rank(y) {
                x
            } else {
                y
            }
        }
    }
}

fn cmp_vals(a: &V, b: &V) -> Ordering {
    match (a, b) {
        (V::Null, V::Null) => Ordering::Equal,
        (V::Null, _) => Ordering::Greater,
        (_, V::Null) => Ordering::Less,
        (V::Num(x), V::Num(y)) => numeric_cmp(x, y),
        (V::Int(x, _), V::Int(y, _)) => x.cmp(y),
        (V::F8(x), V::F8(y)) => float8_cmp(*x, *y),
        (V::Bool(x), V::Bool(y)) => x.cmp(y),
        _ => out(a).cmp(&out(b)),
    }
}

fn numerr(msg: &'static str) -> E {
    E::from(PgError::new(
        errors::Severity::Error,
        errors::sqlstate::DIVISION_BY_ZERO,
        msg,
        vec![],
    ))
}

fn binop(op: &str, a: V, b: V) -> R<V> {
    if matches!(op, "and" | "or") {
        let (x, y) = (cast(a, T::Bool)?, cast(b, T::Bool)?);
        return Ok(match (op, x, y) {
            ("and", V::Bool(false), _) | ("and", _, V::Bool(false)) => V::Bool(false),
            ("or", V::Bool(true), _) | ("or", _, V::Bool(true)) => V::Bool(true),
            (_, V::Null, _) | (_, _, V::Null) => V::Null,
            (_, V::Bool(x), V::Bool(y)) => V::Bool(if op == "and" { x && y } else { x || y }),
            _ => unreachable!(),
        });
    }
    if op == "||" {
        if matches!(a, V::Null) || matches!(b, V::Null) {
            return Ok(V::Null);
        }
        return Ok(V::Text(out(&a) + &out(&b)));
    }
    let mut t = common(&a, &b);
    if op == "^" && matches!(t, T::Int(_)) {
        t = T::F8; // no integer ^ operator
    }
    if op == "^" && t == T::F4 {
        t = T::F8;
    }
    let (a, b) = (cast(a, t)?, cast(b, t)?);
    if matches!(a, V::Null) || matches!(b, V::Null) {
        return Ok(V::Null);
    }
    if let Some(o) = match op {
        "=" => Some(Ordering::is_eq as fn(Ordering) -> bool),
        "<>" | "!=" => Some(Ordering::is_ne as fn(Ordering) -> bool),
        "<" => Some(Ordering::is_lt as fn(Ordering) -> bool),
        "<=" => Some(Ordering::is_le as fn(Ordering) -> bool),
        ">" => Some(Ordering::is_gt as fn(Ordering) -> bool),
        ">=" => Some(Ordering::is_ge as fn(Ordering) -> bool),
        _ => None,
    } {
        return Ok(V::Bool(o(cmp_vals(&a, &b))));
    }
    Ok(match (a, b) {
        (V::Num(x), V::Num(y)) => V::Num(match op {
            "+" => numeric_add(&x, &y)?,
            "-" => numeric_sub(&x, &y)?,
            "*" => numeric_mul(&x, &y)?,
            "/" => numeric_div(&x, &y)?,
            "%" => numeric_mod(&x, &y)?,
            "^" => numeric_power(&x, &y)?,
            _ => return skip(op),
        }),
        (V::Int(x, w), V::Int(y, _)) => {
            let r = match op {
                "+" => x.checked_add(y),
                "-" => x.checked_sub(y),
                "*" => x.checked_mul(y),
                "/" | "%" if y == 0 => return Err(numerr("division by zero")),
                "/" => x.checked_div(y),
                "%" => Some(x.wrapping_rem(y)),
                _ => return skip(op),
            };
            match r {
                Some(r) => int_range(r, w)?,
                None => int_range(i64::MAX, 4)?,
            }
        }
        (V::F8(x), V::F8(y)) => V::F8(match op {
            "+" => float8pl(x, y)?,
            "-" => float8mi(x, y)?,
            "*" => float8mul(x, y)?,
            "/" => float8div(x, y)?,
            "^" => x.powf(y),
            _ => return skip(op),
        }),
        (a, b) => return skip(format!("{op} on {a:?} {b:?}")),
    })
}

// ---------- tokens and expressions ----------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Id(String),
    Quoted(String),
    Num(String),
    Str(String),
    Op(String),
}

fn lex(s: &str) -> R<Vec<Tok>> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut v = vec![];
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            v.push(Tok::Id(s[st..i].to_ascii_lowercase()));
        } else if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            let st = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.' || b[i] == b'_') {
                i += 1;
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                let mut j = i + 1;
                if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                    j += 1;
                }
                if j < b.len() && b[j].is_ascii_digit() {
                    i = j;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            v.push(Tok::Num(s[st..i].to_string()));
        } else if c == b'\'' {
            let mut out = String::new();
            i += 1;
            loop {
                let Some(&c) = b.get(i) else {
                    return skip("unterminated string");
                };
                if c == b'\'' {
                    if b.get(i + 1) == Some(&b'\'') {
                        out.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                let ch = s[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            v.push(Tok::Str(out));
        } else if c == b'"' {
            let st = i + 1;
            i = st;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            v.push(Tok::Quoted(s[st..i].to_string()));
            i += 1;
        } else {
            let two = s.get(i..i + 2).unwrap_or("");
            let op = if ["::", "<>", "!=", "<=", ">=", "||"].contains(&two) {
                two
            } else {
                &s[i..i + 1]
            };
            if !"()+-*/%^=<>,;.:|!".contains(op.chars().next().unwrap()) {
                return skip(format!("token {op}"));
            }
            i += op.len();
            v.push(Tok::Op(op.to_string()));
        }
    }
    Ok(v)
}

#[derive(Clone, Debug)]
enum Ex {
    Lit(V),
    Col(Option<String>, String),
    Star,
    Neg(Box<Ex>),
    Not(Box<Ex>),
    Bin(String, Box<Ex>, Box<Ex>),
    Cast(Box<Ex>, T),
    Func(String, Vec<Ex>),
    IsNull(Box<Ex>, bool),
}

struct P {
    t: Vec<Tok>,
    i: usize,
}

const KEYWORDS: &[&str] = &[
    "from", "where", "order", "as", "and", "or", "not", "is", "null", "select", "values", "by",
    "group", "limit", "union", "asc", "desc", "true", "false",
];

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }
    fn is_op(&self, o: &str) -> bool {
        self.peek() == Some(&Tok::Op(o.into()))
    }
    fn is_kw(&self, k: &str) -> bool {
        self.peek() == Some(&Tok::Id(k.into()))
    }
    fn eat_op(&mut self, o: &str) -> bool {
        let r = self.is_op(o);
        self.i += r as usize;
        r
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        let r = self.is_kw(k);
        self.i += r as usize;
        r
    }
    fn expect_op(&mut self, o: &str) -> R<()> {
        if self.eat_op(o) {
            Ok(())
        } else {
            skip(format!("expected {o} at {:?}", self.peek()))
        }
    }
    fn ident(&mut self) -> R<String> {
        match self.peek().cloned() {
            Some(Tok::Id(s)) | Some(Tok::Quoted(s)) => {
                self.i += 1;
                Ok(s)
            }
            t => skip(format!("expected identifier, got {t:?}")),
        }
    }

    /// Type name, if one starts here.
    fn type_name(&mut self) -> R<Option<T>> {
        let Some(Tok::Id(name)) = self.peek().cloned() else {
            return Ok(None);
        };
        let t = match name.as_str() {
            "numeric" | "decimal" => T::Num(-1),
            "int2" | "smallint" => T::Int(2),
            "int4" | "int" | "integer" => T::Int(4),
            "int8" | "bigint" => T::Int(8),
            "float8" => T::F8,
            "float4" | "real" => T::F4,
            "double" => {
                if self.t.get(self.i + 1) != Some(&Tok::Id("precision".into())) {
                    return Ok(None);
                }
                self.i += 1;
                T::F8
            }
            "text" => T::Text,
            "bool" | "boolean" => T::Bool,
            _ => return Ok(None),
        };
        self.i += 1;
        if t == T::Num(-1) && self.eat_op("(") {
            let mut mods = vec![];
            loop {
                let neg = self.eat_op("-");
                let Some(Tok::Num(n)) = self.peek().cloned() else {
                    return skip("typmod");
                };
                self.i += 1;
                let n: i32 = n.parse().map_err(|_| E::Skip("typmod".into()))?;
                mods.push(if neg { -n } else { n });
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op(")")?;
            return Ok(Some(T::Num(numerictypmodin(&mods)?)));
        }
        Ok(Some(t))
    }

    fn expr(&mut self) -> R<Ex> {
        self.binary(0)
    }

    fn binary(&mut self, min: u8) -> R<Ex> {
        let mut l = self.unary()?;
        loop {
            let (op, prec) = match self.peek() {
                Some(Tok::Id(k)) if k == "or" => ("or".to_string(), 1),
                Some(Tok::Id(k)) if k == "and" => ("and".to_string(), 2),
                Some(Tok::Id(k)) if k == "is" => ("is".to_string(), 4),
                Some(Tok::Op(o)) => match o.as_str() {
                    "=" | "<>" | "!=" | "<" | ">" | "<=" | ">=" => (o.clone(), 5),
                    "||" => (o.clone(), 6),
                    "+" | "-" => (o.clone(), 7),
                    "*" | "/" | "%" => (o.clone(), 8),
                    "^" => (o.clone(), 9),
                    _ => break,
                },
                _ => break,
            };
            if prec < min {
                break;
            }
            self.i += 1;
            if op == "is" {
                let not = self.eat_kw("not");
                if !self.eat_kw("null") {
                    return skip("IS what?");
                }
                l = Ex::IsNull(Box::new(l), !not);
                continue;
            }
            let r = self.binary(prec + 1)?;
            l = Ex::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn unary(&mut self) -> R<Ex> {
        if self.eat_kw("not") {
            return Ok(Ex::Not(Box::new(self.binary(3)?)));
        }
        if self.eat_op("-") {
            // doNegate: fold into a numeric literal
            if let Some(Tok::Num(n)) = self.peek().cloned() {
                self.i += 1;
                let e = num_lit(&format!("-{n}"))?;
                return self.postfix(e);
            }
            return Ok(Ex::Neg(Box::new(self.binary(10)?)));
        }
        if self.eat_op("+") {
            return self.unary();
        }
        let p = self.primary()?;
        self.postfix(p)
    }

    fn postfix(&mut self, mut e: Ex) -> R<Ex> {
        while self.eat_op("::") {
            let Some(t) = self.type_name()? else {
                return skip(format!("cast to {:?}", self.peek()));
            };
            e = Ex::Cast(Box::new(e), t);
        }
        Ok(e)
    }

    fn primary(&mut self) -> R<Ex> {
        let Some(tok) = self.peek().cloned() else {
            return skip("eof in expr");
        };
        self.i += 1;
        Ok(match tok {
            Tok::Num(n) => num_lit(&n)?,
            Tok::Str(s) => Ex::Lit(V::Unknown(s)),
            Tok::Op(o) if o == "(" => {
                if self.is_kw("select") || self.is_kw("values") {
                    return skip("subquery");
                }
                let e = self.expr()?;
                self.expect_op(")")?;
                e
            }
            Tok::Op(o) if o == "*" => Ex::Star,
            Tok::Id(id) | Tok::Quoted(id) => {
                if id == "null" {
                    return Ok(Ex::Lit(V::Null));
                }
                if id == "true" || id == "false" {
                    return Ok(Ex::Lit(V::Bool(id == "true")));
                }
                if id == "case" || id == "cast" {
                    return skip(id);
                }
                // typed literal: numeric 'x'
                self.i -= 1;
                let save = self.i;
                if let Some(t) = self.type_name()?
                    && let Some(Tok::Str(s)) = self.peek().cloned()
                {
                    self.i += 1;
                    return Ok(Ex::Cast(Box::new(Ex::Lit(V::Unknown(s))), t));
                }
                self.i = save + 1;
                if self.eat_op("(") {
                    let mut args = vec![];
                    if !self.eat_op(")") {
                        loop {
                            args.push(self.expr()?);
                            if self.eat_op(")") {
                                break;
                            }
                            self.expect_op(",")?;
                        }
                    }
                    Ex::Func(id, args)
                } else if self.eat_op(".") {
                    let c = self.ident()?;
                    Ex::Col(Some(id), c)
                } else {
                    Ex::Col(None, id)
                }
            }
            t => return skip(format!("unexpected {t:?}")),
        })
    }
}

fn num_lit(n: &str) -> R<Ex> {
    if n.bytes()
        .all(|c| c.is_ascii_digit() || c == b'-' || c == b'_')
        && let Ok(v) = int8in(n)
    {
        return Ok(Ex::Lit(V::Int(
            v,
            if i32::try_from(v).is_ok() { 4 } else { 8 },
        )));
    }
    Ok(Ex::Lit(V::Num(numeric_in(n, -1)?)))
}

// ---------- evaluation ----------

/// A row: (qualifier, column name, value).
type Row = Vec<(String, String, V)>;

fn col(row: &Row, q: &Option<String>, c: &str) -> R<V> {
    let mut hits = row
        .iter()
        .filter(|(rq, rc, _)| rc == c && q.as_ref().is_none_or(|q| q == rq));
    match hits.next() {
        Some((_, _, v)) => Ok(v.clone()),
        None => skip(format!("no column {c}")),
    }
}

const AGGS: &[&str] = &[
    "avg",
    "sum",
    "max",
    "min",
    "count",
    "stddev",
    "variance",
    "var_samp",
    "var_pop",
    "stddev_samp",
    "stddev_pop",
    "bool_and",
];

fn has_agg(e: &Ex) -> bool {
    match e {
        Ex::Func(f, a) => AGGS.contains(&f.as_str()) || a.iter().any(has_agg),
        Ex::Neg(x) | Ex::Not(x) | Ex::Cast(x, _) | Ex::IsNull(x, _) => has_agg(x),
        Ex::Bin(_, a, b) => has_agg(a) || has_agg(b),
        _ => false,
    }
}

/// Evaluate; `group` is Some(rows) when aggregating.
fn eval(e: &Ex, row: &Row, group: Option<&[Row]>) -> R<V> {
    let ev = |e: &Ex| eval(e, row, group);
    Ok(match e {
        Ex::Lit(v) => v.clone(),
        Ex::Col(q, c) => col(row, q, c)?,
        Ex::Star => return skip("star"),
        Ex::Neg(x) => match ev(x)? {
            V::Num(n) => V::Num(numeric_uminus(&n)),
            V::Int(i, w) => int_range(-i, w)?,
            V::F8(f) => V::F8(-f),
            V::Unknown(s) => V::Num(numeric_uminus(&numeric_in(&s, -1)?)),
            V::Null => V::Null,
            v => return skip(format!("neg {v:?}")),
        },
        Ex::Not(x) => match cast(ev(x)?, T::Bool)? {
            V::Bool(b) => V::Bool(!b),
            v => v,
        },
        Ex::IsNull(x, is) => V::Bool(matches!(ev(x)?, V::Null) == *is),
        Ex::Bin(op, a, b) => binop(op, ev(a)?, ev(b)?)?,
        Ex::Cast(x, t) => cast(ev(x)?, *t)?,
        Ex::Func(f, args) if AGGS.contains(&f.as_str()) => {
            let Some(rows) = group else {
                return skip("aggregate outside aggregation");
            };
            aggregate(f, args, rows)?
        }
        Ex::Func(f, args) => {
            let vals = args.iter().map(ev).collect::<R<Vec<_>>>()?;
            func(f, vals)?
        }
    })
}

fn aggregate(f: &str, args: &[Ex], rows: &[Row]) -> R<V> {
    if f == "count" {
        return Ok(V::Int(rows.len() as i64, 8));
    }
    let [arg] = args else {
        return skip("agg arity");
    };
    let vals: Vec<V> = rows
        .iter()
        .map(|r| eval(arg, r, None))
        .collect::<R<Vec<_>>>()?
        .into_iter()
        .filter(|v| !matches!(v, V::Null))
        .collect();
    if matches!(f, "max" | "min") {
        let best = vals.into_iter().reduce(|a, b| {
            let o = cmp_vals(&a, &b);
            if (f == "max") == (o == Ordering::Less) {
                b
            } else {
                a
            }
        });
        return Ok(best.unwrap_or(V::Null));
    }
    if f == "bool_and" {
        return skip("bool_and");
    }
    let int_input = vals.iter().all(|v| matches!(v, V::Int(..)));
    if f == "sum"
        && int_input
        && !vals.is_empty()
        && vals.iter().all(|v| matches!(v, V::Int(_, 2 | 4)))
    {
        return Ok(V::Int(
            vals.iter()
                .map(|v| if let V::Int(i, _) = v { *i } else { 0 })
                .sum(),
            8,
        ));
    }
    let mut st = NumericAggState::new(true);
    for v in vals {
        match v {
            V::Num(n) => st.accum(&n),
            V::Int(i, _) => st.accum_i64(i),
            V::Unknown(s) => st.accum(&numeric_in(&s, -1)?),
            v => return skip(format!("agg over {v:?}")),
        }
    }
    let r = match f {
        "sum" => st.sum()?,
        "avg" => st.avg()?,
        "stddev" | "stddev_samp" => st.stddev(true)?,
        "stddev_pop" => st.stddev(false)?,
        "variance" | "var_samp" => st.variance(true)?,
        "var_pop" => st.variance(false)?,
        _ => return skip(f),
    };
    Ok(r.map_or(V::Null, V::Num))
}

fn to_num(v: V) -> R<Vec<u8>> {
    match cast(v, T::Num(-1))? {
        V::Num(n) => Ok(n),
        _ => skip("null arg"),
    }
}
fn to_i32(v: V) -> R<i32> {
    match cast(v, T::Int(4))? {
        V::Int(i, _) => Ok(i as i32),
        _ => skip("null arg"),
    }
}

fn func(f: &str, a: Vec<V>) -> R<V> {
    let strict = !matches!(f, "coalesce" | "nullif");
    if strict && a.iter().any(|v| matches!(v, V::Null)) {
        return Ok(V::Null);
    }
    let any_float = a.iter().any(|v| matches!(v, V::F8(_) | V::F4(_)));
    if any_float && !matches!(f, "coalesce" | "nullif") {
        return skip(format!("float {f}"));
    }
    let one = |a: Vec<V>| -> R<Vec<u8>> {
        let [x] = <[V; 1]>::try_from(a).map_err(|_| E::Skip("arity".into()))?;
        to_num(x)
    };
    let two = |a: Vec<V>| -> R<(Vec<u8>, Vec<u8>)> {
        let [x, y] = <[V; 2]>::try_from(a).map_err(|_| E::Skip("arity".into()))?;
        Ok((to_num(x)?, to_num(y)?))
    };
    let int_only = !a.is_empty() && a.iter().all(|v| matches!(v, V::Int(..)));
    Ok(V::Num(match f {
        "abs" if int_only => {
            let V::Int(i, w) = a[0] else { unreachable!() };
            return int_range(i.abs(), w);
        }
        "abs" => numeric_abs(&one(a)?),
        "sign" => numeric_sign(&one(a)?),
        "ceil" | "ceiling" => numeric_ceil(&one(a)?)?,
        "floor" => numeric_floor(&one(a)?)?,
        "sqrt" => numeric_sqrt(&one(a)?)?,
        "exp" => numeric_exp(&one(a)?)?,
        "ln" => numeric_ln(&one(a)?)?,
        "log10" => numeric_log(&int8_numeric(10), &one(a)?)?,
        "log" if a.len() == 1 => numeric_log(&int8_numeric(10), &one(a)?)?,
        "log" => {
            let (x, y) = two(a)?;
            numeric_log(&x, &y)?
        }
        "power" | "pow" => {
            let (x, y) = two(a)?;
            numeric_power(&x, &y)?
        }
        "mod" => {
            let (x, y) = two(a)?;
            numeric_mod(&x, &y)?
        }
        "div" => {
            let (x, y) = two(a)?;
            numeric_div_trunc(&x, &y)?
        }
        "gcd" => {
            let (x, y) = two(a)?;
            numeric_gcd(&x, &y)?
        }
        "lcm" => {
            let (x, y) = two(a)?;
            numeric_lcm(&x, &y)?
        }
        "numeric_inc" => numeric_inc(&one(a)?)?,
        "trim_scale" => numeric_trim_scale(&one(a)?)?,
        "scale" => return Ok(numeric_scale(&one(a)?).map_or(V::Null, |s| V::Int(s as i64, 4))),
        "min_scale" => {
            return Ok(numeric_min_scale(&one(a)?).map_or(V::Null, |s| V::Int(s as i64, 4)));
        }
        "round" | "trunc" => {
            let mut it = a.into_iter();
            let x = to_num(it.next().unwrap())?;
            let s = it.next().map(to_i32).transpose()?.unwrap_or(0);
            if f == "round" {
                numeric_round(&x, s)?
            } else {
                numeric_trunc(&x, s)?
            }
        }
        "factorial" => match cast(a[0].clone(), T::Int(8))? {
            V::Int(i, _) => numeric_fac(i)?,
            _ => return skip("factorial"),
        },
        "width_bucket" if a.len() == 4 => {
            let mut it = a.into_iter();
            let (x, b1, b2) = (
                to_num(it.next().unwrap())?,
                to_num(it.next().unwrap())?,
                to_num(it.next().unwrap())?,
            );
            let c = to_i32(it.next().unwrap())?;
            return Ok(V::Int(width_bucket_numeric(&x, &b1, &b2, c)? as i64, 4));
        }
        "pg_lsn" => {
            let v = numeric_pg_lsn(&one(a)?)?;
            return Ok(V::Text(format!("{:X}/{:08X}", v >> 32, v as u32)));
        }
        "numeric" if a.len() == 1 => one(a)?,
        "coalesce" => {
            return Ok(a
                .into_iter()
                .find(|v| !matches!(v, V::Null))
                .unwrap_or(V::Null));
        }
        "nullif" => {
            let [x, y] = <[V; 2]>::try_from(a).map_err(|_| E::Skip("arity".into()))?;
            let eq = binop("=", x.clone(), y)?;
            return Ok(if matches!(eq, V::Bool(true)) {
                V::Null
            } else {
                x
            });
        }
        "substring" => {
            let mut it = a.into_iter();
            let s = out(&it.next().unwrap());
            let from = to_i32(it.next().unwrap())? as usize;
            let len = to_i32(it.next().unwrap())? as usize;
            return Ok(V::Text(s.chars().skip(from - 1).take(len).collect()));
        }
        "pg_input_is_valid" => {
            let (s, t) = (out(&a[0]), out(&a[1]));
            let t = parse_type_str(&t)?;
            return Ok(V::Bool(cast(V::Unknown(s), t).is_ok()));
        }
        _ => return skip(format!("function {f}")),
    }))
}

fn parse_type_str(s: &str) -> R<T> {
    let mut p = P { t: lex(s)?, i: 0 };
    p.type_name()?.ok_or_else(|| E::Skip(format!("type {s}")))
}

// ---------- statements ----------

struct Table {
    cols: Vec<(String, T)>,
    rows: Vec<Vec<V>>,
}

#[derive(Default)]
struct Db {
    tables: HashMap<String, Table>,
    /// Tables a skipped statement should have changed.
    tainted: std::collections::HashSet<String>,
}

/// What a statement produced.
enum Res {
    Nothing,
    Rows(Vec<Vec<String>>, bool),
}

/// A FROM item expanded to rows.
/// Joins a FROM item onto `outer` (function items see the outer row, like
/// LATERAL).
fn from_item(
    p: &mut P,
    db: &Db,
    ctes: &HashMap<String, (Vec<String>, Vec<Vec<V>>)>,
    outer: Vec<Row>,
) -> R<Vec<Row>> {
    let (mut names, mut rows, default_alias): (Vec<String>, Vec<Vec<V>>, String);
    let mut func: Option<(String, Vec<Ex>)> = None;
    if p.eat_op("(") {
        if !p.eat_kw("values") {
            return skip("subquery in FROM");
        }
        let r = values_list(p)?;
        p.expect_op(")")?;
        names = (1..=r.first().map_or(0, Vec::len))
            .map(|i| format!("column{i}"))
            .collect();
        rows = r;
        default_alias = String::new();
    } else {
        let name = p.ident()?;
        if (name == "generate_series" || name == "pg_input_error_info") && p.eat_op("(") {
            let mut args = vec![];
            loop {
                args.push(p.expr()?);
                if p.eat_op(")") {
                    break;
                }
                p.expect_op(",")?;
            }
            names = if name == "generate_series" {
                vec![name.clone()]
            } else {
                ["message", "detail", "hint", "sql_error_code"]
                    .map(String::from)
                    .to_vec()
            };
            default_alias = name.clone();
            rows = vec![];
            func = Some((name, args));
        } else if let Some((n, r)) = ctes.get(&name) {
            names = n.clone();
            rows = r.clone();
            default_alias = name;
        } else if let Some(t) = db.tables.get(&name) {
            names = t.cols.iter().map(|c| c.0.clone()).collect();
            rows = t.rows.clone();
            default_alias = name;
        } else {
            return skip(format!("relation {name}"));
        }
        if db.tainted.contains(&default_alias) {
            return skip("table filled by a skipped statement");
        }
    }
    p.eat_kw("as");
    let mut alias = default_alias;
    if let Some(Tok::Id(a)) = p.peek().cloned()
        && !KEYWORDS.contains(&a.as_str())
    {
        p.i += 1;
        alias = a;
        if p.eat_op("(") {
            let mut i = 0;
            loop {
                let c = p.ident()?;
                if i < names.len() {
                    names[i] = c;
                }
                i += 1;
                if p.eat_op(")") {
                    break;
                }
                p.expect_op(",")?;
            }
        } else if names == ["generate_series"] {
            names = vec![alias.clone()];
        }
    }
    let mut joined = vec![];
    for o in outer {
        if let Some((f, args)) = &func {
            let a = args
                .iter()
                .map(|e| eval(e, &o, None))
                .collect::<R<Vec<_>>>()?;
            rows = if f == "generate_series" {
                generate_series(a)?
            } else {
                input_error_info(a)?
            };
        }
        for r in &rows {
            let mut row = o.clone();
            row.extend(
                names
                    .iter()
                    .cloned()
                    .zip(r.iter().cloned())
                    .map(|(n, v)| (alias.clone(), n, v)),
            );
            joined.push(row);
        }
    }
    Ok(joined)
}

fn input_error_info(a: Vec<V>) -> R<Vec<Vec<V>>> {
    let t = parse_type_str(&out(&a[1]))?;
    Ok(vec![match cast(V::Unknown(out(&a[0])), t) {
        Ok(_) => vec![V::Null; 4],
        Err(E::Sql(e)) => vec![
            V::Text(e.message.render()),
            e.detail.clone().map_or(V::Null, |d| V::Text(d.render())),
            e.hint.clone().map_or(V::Null, |d| V::Text(d.render())),
            V::Text(e.code.as_str().into()),
        ],
        Err(e) => return Err(e),
    }])
}

fn generate_series(a: Vec<V>) -> R<Vec<Vec<V>>> {
    let numeric = a.iter().any(|v| matches!(v, V::Num(_)));
    if !numeric {
        let ints: Vec<i64> = a
            .into_iter()
            .map(|v| match cast(v, T::Int(8))? {
                V::Int(i, _) => Ok(i),
                _ => skip("null"),
            })
            .collect::<R<_>>()?;
        let step = ints.get(2).copied().unwrap_or(1);
        if step == 0 {
            return skip("zero step");
        }
        let mut v = vec![];
        let mut i = ints[0];
        while (step > 0 && i <= ints[1]) || (step < 0 && i >= ints[1]) {
            v.push(vec![V::Int(i, 4)]);
            i += step;
        }
        return Ok(v);
    }
    let mut it = a.into_iter().map(to_num);
    let (start, stop) = (it.next().unwrap()?, it.next().unwrap()?);
    let step = it.next().transpose()?;
    generate_series_numeric(&start, &stop, step.as_deref())?
        .map(|v| Ok(vec![V::Num(v?)]))
        .collect()
}

fn values_list(p: &mut P) -> R<Vec<Vec<V>>> {
    let mut rows = vec![];
    loop {
        p.expect_op("(")?;
        let mut r = vec![];
        loop {
            r.push(eval(&p.expr()?, &vec![], None)?);
            if p.eat_op(")") {
                break;
            }
            p.expect_op(",")?;
        }
        rows.push(r);
        if !p.eat_op(",") {
            break;
        }
    }
    // VALUES columns get a common type (unknown literals resolve to it).
    if let Some(first) = rows.first() {
        for c in 0..first.len() {
            let t = rows.iter().fold(None, |t: Option<V>, r| match t {
                None => Some(r[c].clone()),
                Some(x) => Some(match common(&x, &r[c]) {
                    T::Num(_) => V::Num(vec![]),
                    _ if type_of(&x).is_some() => x,
                    _ => r[c].clone(),
                }),
            });
            let t = t.and_then(|v| type_of(&v)).unwrap_or(T::Text);
            for r in rows.iter_mut() {
                let v = std::mem::replace(&mut r[c], V::Null);
                r[c] = cast(v, t)?;
            }
        }
    }
    Ok(rows)
}

/// SELECT; `top` is false inside a CTE (stops at its closing paren).
fn select(p: &mut P, db: &Db, top: bool) -> R<(Vec<String>, Vec<Vec<V>>, bool)> {
    let mut ctes = HashMap::new();
    if p.eat_kw("with") {
        loop {
            let name = p.ident()?;
            let mut cols = vec![];
            if p.eat_op("(") {
                loop {
                    cols.push(p.ident()?);
                    if p.eat_op(")") {
                        break;
                    }
                    p.expect_op(",")?;
                }
            }
            if !p.eat_kw("as") || !p.eat_op("(") {
                return skip("CTE");
            }
            let rows = if p.eat_kw("values") {
                values_list(p)?
            } else {
                let (names, rows, _) = select(p, db, false)?;
                if cols.is_empty() {
                    cols = names;
                }
                rows
            };
            p.expect_op(")")?;
            ctes.insert(name, (cols, rows));
            if !p.eat_op(",") {
                break;
            }
        }
    }
    if !p.eat_kw("select") {
        return skip("not a select");
    }
    let mut targets = vec![];
    loop {
        let e = p.expr()?;
        let mut name = String::new();
        if p.eat_kw("as") {
            name = p.ident()?;
        } else if let Some(Tok::Id(a)) | Some(Tok::Quoted(a)) = p.peek().cloned()
            && !KEYWORDS.contains(&a.as_str())
        {
            p.i += 1;
            name = a;
        }
        targets.push((e, name));
        if !p.eat_op(",") {
            break;
        }
    }
    let mut rows: Vec<Row> = vec![vec![]];
    if p.eat_kw("from") {
        loop {
            rows = from_item(p, db, &ctes, rows)?;
            if !p.eat_op(",") {
                break;
            }
        }
    }
    if p.eat_kw("where") {
        let cond = p.expr()?;
        let mut keep = vec![];
        for r in rows {
            if matches!(eval(&cond, &r, None)?, V::Bool(true)) {
                keep.push(r);
            }
        }
        rows = keep;
    }
    let mut order = vec![];
    if p.eat_kw("order") {
        if !p.eat_kw("by") {
            return skip("order");
        }
        loop {
            order.push(p.expr()?);
            if p.eat_kw("desc") {
                return skip("desc");
            }
            p.eat_kw("asc");
            if !p.eat_op(",") {
                break;
            }
        }
    }
    p.eat_op(";");
    if top && p.peek().is_some() {
        return skip(format!("trailing {:?}", p.peek()));
    }
    let agg = targets.iter().any(|t| has_agg(&t.0));
    let names: Vec<String> = targets.iter().map(|t| t.1.clone()).collect();
    let mut out_rows: Vec<(Vec<V>, Vec<V>)> = vec![];
    if agg {
        let vals = targets
            .iter()
            .map(|(e, _)| eval(e, rows.first().unwrap_or(&vec![]), Some(&rows)))
            .collect::<R<Vec<_>>>()?;
        out_rows.push((vals, vec![]));
    } else {
        for r in &rows {
            let mut vals = vec![];
            for (e, _) in &targets {
                if let Ex::Star = e {
                    vals.extend(r.iter().map(|c| c.2.clone()));
                } else {
                    vals.push(eval(e, r, None)?);
                }
            }
            let keys = order
                .iter()
                .map(|o| match o {
                    Ex::Lit(V::Int(i, _)) => Ok(vals[*i as usize - 1].clone()),
                    Ex::Col(None, c) if names.contains(c) => {
                        Ok(vals[names.iter().position(|n| n == c).unwrap()].clone())
                    }
                    e => eval(e, r, None),
                })
                .collect::<R<Vec<_>>>()?;
            out_rows.push((vals, keys));
        }
    }
    let ordered = !order.is_empty();
    if ordered {
        out_rows.sort_by(|a, b| {
            a.1.iter()
                .zip(&b.1)
                .map(|(x, y)| cmp_vals(x, y))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        });
    }
    Ok((names, out_rows.into_iter().map(|r| r.0).collect(), ordered))
}

fn statement(sql: &str, db: &mut Db) -> R<Res> {
    let mut p = P { t: lex(sql)?, i: 0 };
    let Some(Tok::Id(first)) = p.peek().cloned() else {
        return skip("empty");
    };
    match first.as_str() {
        "select" | "with" => {
            let (_, rows, ordered) = select(&mut p, db, true)?;
            Ok(Res::Rows(
                rows.iter().map(|r| r.iter().map(out).collect()).collect(),
                ordered,
            ))
        }
        "begin" | "commit" | "rollback" | "vacuum" => Ok(Res::Nothing),
        // Settings here only affect to_char (lc_numeric) and plans.
        "set" | "reset" => Ok(Res::Nothing),
        "create" => {
            p.i += 1;
            p.eat_kw("temp");
            if !p.eat_kw("table") {
                if p.eat_kw("unique") || p.is_kw("index") {
                    return Ok(Res::Nothing);
                }
                return skip("create what");
            }
            let name = p.ident()?;
            p.expect_op("(")?;
            let mut cols = vec![];
            loop {
                let c = p.ident()?;
                let Some(t) = p.type_name()? else {
                    return skip("column type");
                };
                cols.push((c, t));
                if p.eat_op(")") {
                    break;
                }
                p.expect_op(",")?;
            }
            db.tables.insert(name, Table { cols, rows: vec![] });
            Ok(Res::Nothing)
        }
        "drop" => {
            p.i += 1;
            p.eat_kw("table");
            db.tables.remove(&p.ident()?);
            Ok(Res::Nothing)
        }
        "delete" => {
            p.i += 1;
            p.eat_kw("from");
            let t = p.ident()?;
            if p.peek().is_some_and(|t| t != &Tok::Op(";".into())) {
                return skip("DELETE WHERE");
            }
            db.tables
                .get_mut(&t)
                .ok_or_else(|| E::Skip("no table".into()))?
                .rows
                .clear();
            Ok(Res::Nothing)
        }
        "insert" => {
            p.i += 1;
            p.eat_kw("into");
            let name = p.ident()?;
            let tcols = db
                .tables
                .get(&name)
                .ok_or_else(|| E::Skip(format!("no table {name}")))?
                .cols
                .clone();
            let mut target: Vec<usize> = (0..tcols.len()).collect();
            if p.eat_op("(") {
                target.clear();
                loop {
                    let c = p.ident()?;
                    target.push(
                        tcols
                            .iter()
                            .position(|x| x.0 == c)
                            .ok_or_else(|| E::Skip("col".into()))?,
                    );
                    if p.eat_op(")") {
                        break;
                    }
                    p.expect_op(",")?;
                }
            }
            let rows = if p.eat_kw("values") {
                let mut rows = vec![];
                loop {
                    p.expect_op("(")?;
                    let mut r = vec![];
                    loop {
                        r.push(eval(&p.expr()?, &vec![], None)?);
                        if p.eat_op(")") {
                            break;
                        }
                        p.expect_op(",")?;
                    }
                    rows.push(r);
                    if !p.eat_op(",") {
                        break;
                    }
                }
                rows
            } else if p.is_kw("select") || p.is_kw("with") {
                select(&mut p, db, true)?.1
            } else {
                return skip("insert source");
            };
            let mut new = vec![];
            for r in rows {
                let mut full = vec![V::Null; tcols.len()];
                for (v, &c) in r.into_iter().zip(&target) {
                    full[c] = cast(v, tcols[c].1)?;
                }
                new.push(full);
            }
            db.tables.get_mut(&name).unwrap().rows.extend(new);
            Ok(Res::Nothing)
        }
        _ => skip(format!("statement {first}")),
    }
}

// ---------- the expected file ----------

/// Statements of an expected file with the output that follows each.
fn blocks(text: &str) -> Vec<(String, Vec<String>)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = vec![];
    let mut i = 0;
    let is_output = |l: &str| {
        l.is_empty()
            || l.starts_with([' ', '-', '('])
            || [
                "ERROR:", "DETAIL:", "HINT:", "LINE ", "CONTEXT:", "NOTICE:", "WARNING:", "QUERY:",
                "\\.",
            ]
            .iter()
            .any(|p| l.starts_with(p))
    };
    while i < lines.len() {
        let l = lines[i];
        if is_output(l) {
            i += 1;
            continue;
        }
        let mut sql = String::new();
        loop {
            let l = lines[i];
            sql.push_str(l);
            sql.push('\n');
            i += 1;
            let code = strip_comment(l);
            if code.trim_end().ends_with(';') || l.starts_with('\\') || i >= lines.len() {
                break;
            }
        }
        let mut output = vec![];
        let comment = |l: &str| l.starts_with("--") && !l.bytes().all(|c| c == b'-' || c == b'+');
        while i < lines.len() && is_output(lines[i]) && !comment(lines[i]) {
            output.push(lines[i].to_string());
            i += 1;
        }
        out.push((sql, output));
    }
    out
}

fn strip_comment(l: &str) -> &str {
    let mut q = false;
    let b = l.as_bytes();
    for i in 0..b.len() {
        match b[i] {
            b'\'' => q = !q,
            b'-' if !q && b.get(i + 1) == Some(&b'-') => return &l[..i],
            _ => {}
        }
    }
    l
}

/// Expected rows (cells trimmed) or error lines.
fn expected(output: &[String]) -> (Vec<Vec<String>>, Vec<String>) {
    let errs: Vec<String> = output
        .iter()
        .filter(|l| l.starts_with("ERROR:") || l.starts_with("DETAIL:"))
        .cloned()
        .collect();
    let mut rows = vec![];
    if let Some(d) = output
        .iter()
        .position(|l| l.starts_with("---") || l.starts_with("-+"))
    {
        for l in &output[d + 1..] {
            if l.starts_with('(') && l.ends_with(')') && (l.contains(" row")) {
                break;
            }
            rows.push(l.split('|').map(|c| c.trim().to_string()).collect());
        }
    }
    (rows, errs)
}

fn err_lines(e: &PgError) -> Vec<String> {
    let mut v = vec![format!("ERROR:  {}", e.message.render())];
    if let Some(d) = &e.detail {
        v.push(format!("DETAIL:  {}", d.render()));
    }
    v
}

struct Stats {
    total: usize,
    run: usize,
    failures: Vec<String>,
}

fn run_file(name: &str) -> Stats {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../upstream/src/test/regress/expected")
        .join(format!("{name}.out"));
    let text = std::fs::read_to_string(path).unwrap();
    let mut db = Db::default();
    let mut st = Stats {
        total: 0,
        run: 0,
        failures: vec![],
    };
    let mut skipped: HashMap<String, usize> = HashMap::new();
    for (sql, output) in blocks(&text) {
        st.total += 1;
        let (want_rows, want_err) = expected(&output);
        let got = statement(&sql, &mut db);
        if let Err(E::Skip(_)) = &got
            && let Ok(t) = lex(&sql)
        {
            // A skipped write leaves its table unknown: skip later reads.
            let id = |i: usize| match t.get(i) {
                Some(Tok::Id(s)) => s.clone(),
                _ => String::new(),
            };
            let target = match id(0).as_str() {
                "copy" | "update" => id(1),
                "insert" => id(2),
                _ => String::new(),
            };
            db.tainted.insert(target);
        }
        let fail = |st: &mut Stats, got: String| {
            st.failures.push(format!(
                "{name}: {}\n  want: {:?} {:?}\n  got:  {got}",
                sql.trim(),
                want_err,
                want_rows.iter().take(5).collect::<Vec<_>>()
            ))
        };
        match got {
            Err(E::Skip(why)) => {
                if std::env::var("SHOW_SKIPS").is_ok() {
                    eprintln!("skip ({why}): {}", sql.trim());
                }
                let key: String = why.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
                *skipped.entry(key).or_default() += 1;
            }
            Err(E::Sql(e)) => {
                st.run += 1;
                let got = err_lines(&e);
                if got != want_err {
                    fail(&mut st, format!("{got:?}"));
                }
            }
            Ok(Res::Nothing) => {
                st.run += 1;
                if !want_err.is_empty() || !want_rows.is_empty() {
                    fail(&mut st, "no output".into());
                }
            }
            Ok(Res::Rows(mut rows, ordered)) => {
                st.run += 1;
                let mut want = want_rows.clone();
                if !ordered {
                    rows.sort();
                    want.sort();
                }
                if !want_err.is_empty() || rows != want {
                    let diff = rows
                        .iter()
                        .zip(&want)
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("first diff: got {a:?} want {b:?}"))
                        .unwrap_or_else(|| format!("{} rows vs {}", rows.len(), want.len()));
                    fail(&mut st, diff);
                }
            }
        }
    }
    let mut sk: Vec<_> = skipped.into_iter().collect();
    sk.sort_by_key(|k| std::cmp::Reverse(k.1));
    eprintln!(
        "{name}: {} statements, {} run, {} pass; skipped: {sk:?}",
        st.total,
        st.run,
        st.run - st.failures.len()
    );
    st
}

#[test]
fn numeric_expected() {
    let mut failures = vec![];
    for name in ["numeric", "numeric_big"] {
        let st = run_file(name);
        assert!(
            st.run * 10 > st.total * 7,
            "{name}: only {} of {} statements run",
            st.run,
            st.total
        );
        failures.extend(st.failures);
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
