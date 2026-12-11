//! jsonpath execution: src/backend/utils/adt/jsonpath_exec.c
//! (`jsonb_path_exists/match/query/query_array/query_first` and their
//! `_tz` forms, `@?`/`@@`, and the `JsonPathExists/Query/Value` entry
//! points SQL/JSON uses), lax and strict modes, every item method.
//!
//! Values are [`JV`]: scalars, or containers in place ([`Bin`], stock's
//! `jbvBinary`), so `.keyvalue()` ids — container byte offsets — match.

use std::sync::Arc;

use super::{Item, JsonPath, Val, jpi, operation_name};
use crate::datetime::{DateTimeConfig, TimeTz};
use crate::jsonb::{self, Bin, Child, Datetime, Jv};
use crate::{Datum, Oid, Result, typoid};
use errors::{error, sqlstate};

/// An item value (`JsonbValue` as the executor sees it).
#[derive(Clone, Debug)]
pub enum JV {
    Null,
    Str(String),
    Num(Vec<u8>),
    Bool(bool),
    Bin(Bin),
    Dt(Datetime),
}

impl JV {
    fn from_child(c: Child) -> JV {
        match c {
            Child::Bin(b) => JV::Bin(b),
            Child::Scalar(s) => JV::from_scalar(s),
        }
    }
    fn from_scalar(s: Jv) -> JV {
        match &s {
            Jv::Null => JV::Null,
            Jv::String(s) => JV::Str(s.clone()),
            Jv::Numeric(n) => JV::Num(n.clone()),
            Jv::Bool(b) => JV::Bool(*b),
            Jv::Datetime(d) => JV::Dt(d.clone()),
            Jv::Array(_) | Jv::Object(_) => {
                JV::Bin(Bin::root(jsonb::encode(&s).unwrap_or_default().into()))
            }
        }
    }
    /// The root value of a jsonb datum (a raw scalar is the scalar).
    pub fn root(buf: Arc<[u8]>) -> Result<JV> {
        let b = Bin::root(buf);
        if b.is_scalar() {
            return Ok(JV::from_child(
                b.get_index(0)?.unwrap_or(Child::Scalar(Jv::Null)),
            ));
        }
        Ok(JV::Bin(b))
    }
    /// `JsonbValueToJsonb`'s value.
    pub fn to_jv(&self) -> Result<Jv> {
        Ok(match self {
            JV::Null => Jv::Null,
            JV::Str(s) => Jv::String(s.clone()),
            JV::Num(n) => Jv::Numeric(n.clone()),
            JV::Bool(b) => Jv::Bool(*b),
            JV::Bin(b) => b.to_jv()?,
            JV::Dt(d) => Jv::Datetime(d.clone()),
        })
    }
    /// The `jbvType` code (binary containers are `jbvBinary`).
    fn code(&self) -> u8 {
        match self {
            JV::Null => 0,
            JV::Str(_) => 1,
            JV::Num(_) => 2,
            JV::Bool(_) => 3,
            JV::Bin(_) => 0x12,
            JV::Dt(_) => 0x20,
        }
    }
    /// `JsonbType`: containers report array/object.
    fn jtype(&self) -> u8 {
        match self {
            JV::Bin(b) if b.is_object() => 0x11,
            JV::Bin(_) => 0x10,
            v => v.code(),
        }
    }
    fn is_array(&self) -> bool {
        self.jtype() == 0x10
    }
    fn is_object(&self) -> bool {
        self.jtype() == 0x11
    }
    /// `JsonbTypeName`.
    fn type_name(&self) -> &'static str {
        match self {
            JV::Bin(b) if b.is_object() => "object",
            JV::Bin(_) => "array",
            JV::Null => "null",
            JV::Str(_) => "string",
            JV::Num(_) => "number",
            JV::Bool(_) => "boolean",
            JV::Dt(d) => Jv::Datetime(d.clone()).type_name(),
        }
    }
    fn num(&self) -> Option<&[u8]> {
        match self {
            JV::Num(n) => Some(n),
            _ => None,
        }
    }
    fn str(&self) -> Option<&str> {
        match self {
            JV::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// `JsonbArraySize`: elements of a (non-scalar) array container, else -1.
fn array_size(v: &JV) -> i32 {
    match v {
        JV::Bin(b) if b.is_array() && !b.is_scalar() => b.count() as i32,
        _ => -1,
    }
}

/// A SQL/JSON `PASSING` variable.
#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub typ: Oid,
    pub typmod: i32,
    pub value: Option<Datum>,
}

/// Where `$name` variables come from.
#[derive(Clone, Debug)]
pub enum Vars {
    /// The two-argument operators (`@?`, `@@`).
    None,
    /// The `vars` jsonb argument of the `jsonb_path_*` functions.
    Jsonb(Arc<[u8]>),
    /// SQL/JSON `PASSING` values.
    List(Vec<Var>),
}

/// `JsonPathExecResult`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum R {
    Ok,
    NotFound,
    Error,
}

/// `JsonPathBool`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum B {
    False,
    True,
    Unknown,
}

type Found<'a> = Option<&'a mut Vec<JV>>;

struct Cx<'a> {
    vars: &'a Vars,
    root: JV,
    current: JV,
    base: (Option<Bin>, i32),
    last_generated_object_id: i32,
    innermost_array_size: i32,
    lax: bool,
    ignore_structural_errors: bool,
    throw_errors: bool,
    use_tz: bool,
    dt: &'a DateTimeConfig,
    depth: usize,
    max_depth: usize,
}

impl Cx<'_> {
    /// Keep a WARNING (precision reduced) for the executor to report.
    fn warn(&self, w: Option<errors::PgError>) {
        if let Some(w) = w {
            self.dt.warnings.lock().unwrap().push(w);
        }
    }
}

macro_rules! ret_err {
    ($cx:expr, $e:expr) => {{
        if $cx.throw_errors {
            return Err($e);
        }
        return Ok(R::Error);
    }};
}

fn num_out(n: &[u8]) -> String {
    crate::numeric_out(n)
}

fn is_nan_or_inf(n: &[u8]) -> bool {
    matches!(num_out(n).as_str(), "NaN" | "Infinity" | "-Infinity")
}

/// `wrapItemsInArray`.
pub fn wrap_items(items: &[JV]) -> Result<Jv> {
    Ok(Jv::Array(
        items.iter().map(JV::to_jv).collect::<Result<_>>()?,
    ))
}

impl<'a> Cx<'a> {
    fn exec(&mut self, jsp: &Item, jb: &JV, found: Found) -> Result<R> {
        let lax = self.lax;
        self.exec_opt_unwrap_target(jsp, jb, found, lax)
    }

    /// `executeNextItem` with the next item already looked up.
    fn next_item(&mut self, next: Option<&Item>, v: &JV, found: Found) -> Result<R> {
        match next {
            Some(n) => self.exec(n, v, found),
            None => {
                if let Some(f) = found {
                    f.push(v.clone());
                }
                Ok(R::Ok)
            }
        }
    }

    fn set_base(&mut self, v: &JV, id: i32) -> (Option<Bin>, i32) {
        let old = self.base.clone();
        self.base = (
            match v {
                JV::Bin(b) => Some(b.clone()),
                _ => None,
            },
            id,
        );
        old
    }

    fn unwrap_target_array(
        &mut self,
        jsp: Option<&Item>,
        jb: &JV,
        found: Found,
        unwrap_elements: bool,
    ) -> Result<R> {
        let JV::Bin(b) = jb else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid jsonb array value type: %d",
                jb.code() as i32
            ));
        };
        let b = b.clone();
        self.any_item(jsp, &b, found, 1, 1, 1, false, unwrap_elements)
    }

    #[allow(clippy::too_many_arguments)]
    fn any_item(
        &mut self,
        jsp: Option<&Item>,
        jbc: &Bin,
        mut found: Found,
        level: u32,
        first: u32,
        last: u32,
        ignore_structural_errors: bool,
        unwrap_next: bool,
    ) -> Result<R> {
        let mut res = R::NotFound;
        if level > last {
            return Ok(res);
        }
        let children: Vec<Child> = if jbc.is_object() {
            jbc.pairs()?.into_iter().map(|p| p.1).collect()
        } else {
            jbc.elems()?
        };
        for c in children {
            let v = JV::from_child(c);
            let is_bin = matches!(v, JV::Bin(_));
            if level >= first || (first == u32::MAX && last == u32::MAX && !is_bin) {
                if let Some(jsp) = jsp {
                    if ignore_structural_errors {
                        let saved = self.ignore_structural_errors;
                        self.ignore_structural_errors = true;
                        let r =
                            self.exec_opt_unwrap_target(jsp, &v, found.as_deref_mut(), unwrap_next);
                        self.ignore_structural_errors = saved;
                        res = r?;
                    } else {
                        res = self.exec_opt_unwrap_target(
                            jsp,
                            &v,
                            found.as_deref_mut(),
                            unwrap_next,
                        )?;
                    }
                    if res == R::Error {
                        break;
                    }
                    if res == R::Ok && found.is_none() {
                        break;
                    }
                } else if let Some(f) = found.as_deref_mut() {
                    f.push(v.clone());
                } else {
                    return Ok(R::Ok);
                }
            }
            if level < last
                && let JV::Bin(b) = &v
            {
                res = self.any_item(
                    jsp,
                    b,
                    found.as_deref_mut(),
                    level + 1,
                    first,
                    last,
                    ignore_structural_errors,
                    unwrap_next,
                )?;
                if res == R::Error {
                    break;
                }
                if res == R::Ok && found.is_none() {
                    break;
                }
            }
        }
        Ok(res)
    }

    /// `executeItemOptUnwrapTarget`.
    fn exec_opt_unwrap_target(
        &mut self,
        jsp: &Item,
        jb: &JV,
        found: Found,
        unwrap: bool,
    ) -> Result<R> {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.depth -= 1;
            return Err(crate::json::lex::stack_depth_error(
                self.dt.max_stack_depth_kb,
            ));
        }
        let r = self.exec_inner(jsp, jb, found, unwrap);
        self.depth -= 1;
        r
    }

    fn exec_inner(&mut self, jsp: &Item, jb: &JV, mut found: Found, unwrap: bool) -> Result<R> {
        errors::check_stack_depth()?;
        let next = jsp.next();
        let mut res = R::NotFound;
        let opname = operation_name(jsp.t);
        match jsp.t {
            jpi::Null | jpi::Bool | jpi::Numeric | jpi::String | jpi::Variable => {
                if next.is_none() && found.is_none() && jsp.t != jpi::Variable {
                    return Ok(R::Ok);
                }
                let base = self.base.clone();
                let v = self.get_item(jsp)?;
                res = self.next_item(next, &v, found)?;
                self.base = base;
            }
            jpi::And
            | jpi::Or
            | jpi::Not
            | jpi::IsUnknown
            | jpi::Equal
            | jpi::NotEqual
            | jpi::Less
            | jpi::Greater
            | jpi::LessOrEqual
            | jpi::GreaterOrEqual
            | jpi::Exists
            | jpi::StartsWith
            | jpi::LikeRegex => {
                let st = self.bool_item(jsp, jb, true)?;
                res = self.append_bool(jsp, found, st)?;
            }
            jpi::Add | jpi::Sub | jpi::Mul | jpi::Div | jpi::Mod => {
                return self.binary_arith(jsp, jb, found);
            }
            jpi::Plus | jpi::Minus => return self.unary_arith(jsp, jb, found),
            jpi::AnyArray => {
                if jb.is_array() {
                    let lax = self.lax;
                    res = self.unwrap_target_array(next, jb, found, lax)?;
                } else if self.lax {
                    res = self.next_item(next, jb, found)?;
                } else if !self.ignore_structural_errors {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::SQL_JSON_ARRAY_NOT_FOUND,
                            "jsonpath wildcard array accessor can only be applied to an array"
                        )
                    );
                }
            }
            jpi::AnyKey => {
                if jb.is_object() {
                    let JV::Bin(b) = jb else { unreachable!() };
                    let lax = self.lax;
                    return self.any_item(next, &b.clone(), found, 1, 1, 1, false, lax);
                } else if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                } else if !self.ignore_structural_errors {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::SQL_JSON_OBJECT_NOT_FOUND,
                            "jsonpath wildcard member accessor can only be applied to an object"
                        )
                    );
                }
            }
            jpi::IndexArray => {
                if jb.is_array() || self.lax {
                    let saved_size = self.innermost_array_size;
                    let mut size = array_size(jb);
                    let singleton = size < 0;
                    if singleton {
                        size = 1;
                    }
                    self.innermost_array_size = size;
                    let Val::Array(elems) = &jsp.v else {
                        unreachable!()
                    };
                    'outer: for (from, to) in elems {
                        let (r, index_from) = self.array_index(from, jb)?;
                        res = r;
                        if res == R::Error {
                            break;
                        }
                        let index_to = match to {
                            Some(to) => {
                                let (r, i) = self.array_index(to, jb)?;
                                res = r;
                                if res == R::Error {
                                    break;
                                }
                                i
                            }
                            None => index_from,
                        };
                        let (mut index_from, mut index_to) = (index_from, index_to);
                        if !self.ignore_structural_errors
                            && (index_from < 0 || index_from > index_to || index_to >= size)
                        {
                            // stock returns without restoring the size
                            ret_err!(
                                self,
                                error!(
                                    sqlstate::INVALID_SQL_JSON_SUBSCRIPT,
                                    "jsonpath array subscript is out of bounds"
                                )
                            );
                        }
                        if index_from < 0 {
                            index_from = 0;
                        }
                        if index_to >= size {
                            index_to = size - 1;
                        }
                        res = R::NotFound;
                        let mut index = index_from;
                        while index <= index_to {
                            let v = if singleton {
                                jb.clone()
                            } else {
                                let JV::Bin(b) = jb else { unreachable!() };
                                match b.get_index(index as usize)? {
                                    Some(c) => JV::from_child(c),
                                    None => {
                                        index += 1;
                                        continue;
                                    }
                                }
                            };
                            if next.is_none() && found.is_none() {
                                return Ok(R::Ok);
                            }
                            res = self.next_item(next, &v, found.as_deref_mut())?;
                            if res == R::Error {
                                break;
                            }
                            if res == R::Ok && found.is_none() {
                                break;
                            }
                            index += 1;
                        }
                        if res == R::Error {
                            break 'outer;
                        }
                        if res == R::Ok && found.is_none() {
                            break 'outer;
                        }
                    }
                    self.innermost_array_size = saved_size;
                } else if !self.ignore_structural_errors {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::SQL_JSON_ARRAY_NOT_FOUND,
                            "jsonpath array accessor can only be applied to an array"
                        )
                    );
                }
            }
            jpi::Any => {
                let Val::Any(first, last) = jsp.v else {
                    unreachable!()
                };
                if first == 0 {
                    let saved = self.ignore_structural_errors;
                    self.ignore_structural_errors = true;
                    let r = self.next_item(next, jb, found.as_deref_mut());
                    self.ignore_structural_errors = saved;
                    res = r?;
                    if res == R::Ok && found.is_none() {
                        return Ok(res);
                    }
                }
                if let JV::Bin(b) = jb {
                    let lax = self.lax;
                    res = self.any_item(next, &b.clone(), found, 1, first, last, true, lax)?;
                }
            }
            jpi::Key => {
                if jb.is_object() {
                    let JV::Bin(b) = jb else { unreachable!() };
                    let key = jsp.str();
                    match b.get_key(key)? {
                        Some(c) => {
                            res = self.next_item(next, &JV::from_child(c), found)?;
                        }
                        None if !self.ignore_structural_errors => {
                            if !self.throw_errors {
                                return Ok(R::Error);
                            }
                            return Err(error!(
                                sqlstate::SQL_JSON_MEMBER_NOT_FOUND,
                                "JSON object does not contain key \"%s\"", key
                            ));
                        }
                        None => {}
                    }
                } else if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                } else if !self.ignore_structural_errors {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::SQL_JSON_MEMBER_NOT_FOUND,
                            "jsonpath member accessor can only be applied to an object"
                        )
                    );
                }
            }
            jpi::Current => {
                let cur = self.current.clone();
                res = self.next_item(next, &cur, found)?;
            }
            jpi::Root => {
                let root = self.root.clone();
                let base = self.set_base(&root, 0);
                res = self.next_item(next, &root, found)?;
                self.base = base;
            }
            jpi::Filter => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                let st = self.nested_bool_item(jsp.arg().unwrap(), jb)?;
                if st != B::True {
                    res = R::NotFound;
                } else {
                    res = self.next_item(next, jb, found)?;
                }
            }
            jpi::Type => {
                let v = JV::Str(jb.type_name().to_string());
                res = self.next_item(next, &v, found)?;
            }
            jpi::Size => {
                let mut size = array_size(jb);
                if size < 0 {
                    if !self.lax {
                        if !self.ignore_structural_errors {
                            ret_err!(
                                self,
                                error!(
                                    sqlstate::SQL_JSON_ARRAY_NOT_FOUND,
                                    "jsonpath item method .%s() can only be applied to an array",
                                    opname
                                )
                            );
                        }
                        return Ok(res);
                    }
                    size = 1;
                }
                let v = JV::Num(crate::int8_numeric(size as i64));
                res = self.next_item(next, &v, found)?;
            }
            jpi::Abs | jpi::Floor | jpi::Ceiling => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                let Some(n) = jb.num() else {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                            "jsonpath item method .%s() can only be applied to a numeric value",
                            opname
                        )
                    );
                };
                let r = match jsp.t {
                    jpi::Abs => crate::numeric_abs(n),
                    jpi::Floor => crate::numeric_floor(n)?,
                    _ => crate::numeric_ceil(n)?,
                };
                if next.is_none() && found.is_none() {
                    return Ok(R::Ok);
                }
                return self.next_item(next, &JV::Num(r), found);
            }
            jpi::Double => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                let invalid = |s: &str| {
                    error!(
                        sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                        "argument \"%s\" of jsonpath item method .%s() is invalid for type %s",
                        s,
                        opname,
                        "double precision"
                    )
                };
                let naninf = || {
                    error!(
                        sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                        "NaN or Infinity is not allowed for jsonpath item method .%s()", opname
                    )
                };
                let out = match jb {
                    JV::Num(n) => {
                        let tmp = num_out(n);
                        let Ok(val) = crate::float8in(&tmp) else {
                            ret_err!(self, invalid(&tmp));
                        };
                        if val.is_infinite() || val.is_nan() {
                            ret_err!(self, naninf());
                        }
                        jb.clone()
                    }
                    JV::Str(s) => {
                        let Ok(val) = crate::float8in(s) else {
                            ret_err!(self, invalid(s));
                        };
                        if val.is_infinite() || val.is_nan() {
                            ret_err!(self, naninf());
                        }
                        JV::Num(crate::float8_numeric(val)?)
                    }
                    _ => ret_err!(
                        self,
                        error!(
                            sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                            "jsonpath item method .%s() can only be applied to a string or numeric value",
                            opname
                        )
                    ),
                };
                res = self.next_item(next, &out, found)?;
            }
            jpi::Datetime
            | jpi::Date
            | jpi::Time
            | jpi::TimeTz
            | jpi::Timestamp
            | jpi::TimestampTz => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                return self.datetime_method(jsp, jb, found);
            }
            jpi::KeyValue => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                return self.keyvalue(jsp, jb, found);
            }
            jpi::Last => {
                if self.innermost_array_size < 0 {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "evaluating jsonpath LAST outside of array subscript"
                    ));
                }
                if next.is_none() && found.is_none() {
                    return Ok(R::Ok);
                }
                let last = self.innermost_array_size - 1;
                res = self.next_item(next, &JV::Num(crate::int8_numeric(last as i64)), found)?;
            }
            jpi::Bigint | jpi::Integer => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                let tname = if jsp.t == jpi::Bigint {
                    "bigint"
                } else {
                    "integer"
                };
                let invalid = |s: &str| {
                    error!(
                        sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                        "argument \"%s\" of jsonpath item method .%s() is invalid for type %s",
                        s,
                        opname,
                        tname
                    )
                };
                let v: i64 = match jb {
                    JV::Num(n) => {
                        let r = if jsp.t == jpi::Bigint {
                            crate::numeric_int8(n)
                        } else {
                            crate::numeric_int4(n).map(|v| v as i64)
                        };
                        match r {
                            Ok(v) => v,
                            Err(_) => ret_err!(self, invalid(&num_out(n))),
                        }
                    }
                    JV::Str(s) => {
                        let r = if jsp.t == jpi::Bigint {
                            crate::int8in(s)
                        } else {
                            crate::int4in(s).map(|v| v as i64)
                        };
                        match r {
                            Ok(v) => v,
                            Err(_) => ret_err!(self, invalid(s)),
                        }
                    }
                    _ => ret_err!(
                        self,
                        error!(
                            sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                            "jsonpath item method .%s() can only be applied to a string or numeric value",
                            opname
                        )
                    ),
                };
                res = self.next_item(next, &JV::Num(crate::int8_numeric(v)), found)?;
            }
            jpi::Boolean => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                let invalid = |s: &str| {
                    error!(
                        sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                        "argument \"%s\" of jsonpath item method .%s() is invalid for type %s",
                        s,
                        opname,
                        "boolean"
                    )
                };
                let b = match jb {
                    JV::Bool(b) => *b,
                    JV::Num(n) => {
                        let tmp = num_out(n);
                        match crate::int4in(&tmp) {
                            Ok(i) => i != 0,
                            Err(_) => ret_err!(self, invalid(&tmp)),
                        }
                    }
                    JV::Str(s) => match crate::parse_bool(s) {
                        Some(b) => b,
                        None => ret_err!(self, invalid(s)),
                    },
                    _ => ret_err!(
                        self,
                        error!(
                            sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                            "jsonpath item method .%s() can only be applied to a boolean, string, or numeric value",
                            opname
                        )
                    ),
                };
                res = self.next_item(next, &JV::Bool(b), found)?;
            }
            jpi::Decimal | jpi::Number => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                let naninf = || {
                    error!(
                        sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                        "NaN or Infinity is not allowed for jsonpath item method .%s()", opname
                    )
                };
                let invalid = |s: &str| {
                    error!(
                        sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                        "argument \"%s\" of jsonpath item method .%s() is invalid for type %s",
                        s,
                        opname,
                        "numeric"
                    )
                };
                let (mut num, numstr) = match jb {
                    JV::Num(n) => {
                        if is_nan_or_inf(n) {
                            ret_err!(self, naninf());
                        }
                        (n.clone(), num_out(n))
                    }
                    JV::Str(s) => {
                        let n = match crate::numeric_in(s, -1) {
                            Ok(n) => n,
                            Err(_) => ret_err!(self, invalid(s)),
                        };
                        if is_nan_or_inf(&n) {
                            ret_err!(self, naninf());
                        }
                        (n, s.clone())
                    }
                    _ => ret_err!(
                        self,
                        error!(
                            sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                            "jsonpath item method .%s() can only be applied to a string or numeric value",
                            opname
                        )
                    ),
                };
                if jsp.t == jpi::Decimal
                    && let Some(l) = jsp.left()
                {
                    let Val::Num(p) = &l.v else {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "invalid jsonpath item type for .decimal() precision"
                        ));
                    };
                    let Ok(precision) = crate::numeric_int4(p) else {
                        ret_err!(
                            self,
                            error!(
                                sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                                "precision of jsonpath item method .%s() is out of range for type integer",
                                opname
                            )
                        );
                    };
                    let mut scale = 0;
                    if let Some(r) = jsp.right() {
                        let Val::Num(sv) = &r.v else {
                            return Err(error!(
                                sqlstate::INTERNAL_ERROR,
                                "invalid jsonpath item type for .decimal() scale"
                            ));
                        };
                        let Ok(s) = crate::numeric_int4(sv) else {
                            ret_err!(
                                self,
                                error!(
                                    sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                                    "scale of jsonpath item method .%s() is out of range for type integer",
                                    opname
                                )
                            );
                        };
                        scale = s;
                    }
                    let dtypmod = match crate::make_numeric_typmod(precision, scale) {
                        Ok(t) => t,
                        Err(e) if self.throw_errors => return Err(e),
                        Err(_) => return Ok(R::Error),
                    };
                    num = match crate::numeric_in(&numstr, dtypmod) {
                        Ok(n) => n,
                        Err(_) => ret_err!(self, invalid(&numstr)),
                    };
                }
                res = self.next_item(next, &JV::Num(num), found)?;
            }
            jpi::StringFunc => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                let s = match jb {
                    JV::Str(s) => s.clone(),
                    JV::Num(n) => num_out(n),
                    JV::Bool(b) => if *b { "true" } else { "false" }.to_string(),
                    JV::Dt(d) => {
                        crate::json::encode_datetime(&d.value, d.typ, Some(d.tz), self.dt)?
                    }
                    _ => ret_err!(
                        self,
                        error!(
                            sqlstate::NON_NUMERIC_SQL_JSON_ITEM,
                            "jsonpath item method .%s() can only be applied to a boolean, string, numeric, or datetime value",
                            opname
                        )
                    ),
                };
                res = self.next_item(next, &JV::Str(s), found)?;
            }
            jpi::StrReplace
            | jpi::StrLower
            | jpi::StrUpper
            | jpi::StrLtrim
            | jpi::StrRtrim
            | jpi::StrBtrim
            | jpi::StrInitcap
            | jpi::StrSplitPart => {
                if unwrap && jb.is_array() {
                    return self.unwrap_target_array(Some(jsp), jb, found, false);
                }
                return self.string_method(jsp, jb, found);
            }
            t => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized jsonpath item type: %d", t as i32
                ));
            }
        }
        Ok(res)
    }

    /// `getArrayIndex`.
    fn array_index(&mut self, jsp: &Item, jb: &JV) -> Result<(R, i32)> {
        let mut found = vec![];
        let res = self.exec(jsp, jb, Some(&mut found))?;
        if res == R::Error {
            return Ok((res, 0));
        }
        let n = match (found.len(), found.first()) {
            (1, Some(JV::Num(n))) => n.clone(),
            _ => {
                if self.throw_errors {
                    return Err(error!(
                        sqlstate::INVALID_SQL_JSON_SUBSCRIPT,
                        "jsonpath array subscript is not a single numeric value"
                    ));
                }
                return Ok((R::Error, 0));
            }
        };
        let t = crate::numeric_trunc(&n, 0)?;
        match crate::numeric_int4(&t) {
            Ok(i) => Ok((R::Ok, i)),
            Err(_) => {
                if self.throw_errors {
                    return Err(error!(
                        sqlstate::INVALID_SQL_JSON_SUBSCRIPT,
                        "jsonpath array subscript is out of integer range"
                    ));
                }
                Ok((R::Error, 0))
            }
        }
    }

    /// `executeItemOptUnwrapResult`.
    fn opt_unwrap_result(
        &mut self,
        jsp: &Item,
        jb: &JV,
        unwrap: bool,
        found: &mut Vec<JV>,
    ) -> Result<R> {
        if unwrap && self.lax {
            let mut seq = vec![];
            let res = self.exec(jsp, jb, Some(&mut seq))?;
            if res == R::Error {
                return Ok(res);
            }
            for item in seq {
                if item.is_array() {
                    self.unwrap_target_array(None, &item, Some(found), false)?;
                } else {
                    found.push(item);
                }
            }
            return Ok(R::Ok);
        }
        self.exec(jsp, jb, Some(found))
    }

    fn opt_unwrap_result_nothrow(
        &mut self,
        jsp: &Item,
        jb: &JV,
        unwrap: bool,
        found: &mut Vec<JV>,
    ) -> Result<R> {
        let t = self.throw_errors;
        self.throw_errors = false;
        let r = self.opt_unwrap_result(jsp, jb, unwrap, found);
        self.throw_errors = t;
        r
    }

    /// `executeBoolItem`.
    fn bool_item(&mut self, jsp: &Item, jb: &JV, can_have_next: bool) -> Result<B> {
        errors::check_stack_depth()?;
        if !can_have_next && jsp.next.is_some() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "boolean jsonpath item cannot have next item"
            ));
        }
        match jsp.t {
            jpi::And => {
                let res = self.bool_item(jsp.left().unwrap(), jb, false)?;
                if res == B::False {
                    return Ok(B::False);
                }
                let res2 = self.bool_item(jsp.right().unwrap(), jb, false)?;
                Ok(if res2 == B::True { res } else { res2 })
            }
            jpi::Or => {
                let res = self.bool_item(jsp.left().unwrap(), jb, false)?;
                if res == B::True {
                    return Ok(B::True);
                }
                let res2 = self.bool_item(jsp.right().unwrap(), jb, false)?;
                Ok(if res2 == B::False { res } else { res2 })
            }
            jpi::Not => {
                let res = self.bool_item(jsp.arg().unwrap(), jb, false)?;
                Ok(match res {
                    B::Unknown => B::Unknown,
                    B::True => B::False,
                    B::False => B::True,
                })
            }
            jpi::IsUnknown => {
                let res = self.bool_item(jsp.arg().unwrap(), jb, false)?;
                Ok(if res == B::Unknown { B::True } else { B::False })
            }
            jpi::Equal
            | jpi::NotEqual
            | jpi::Less
            | jpi::Greater
            | jpi::LessOrEqual
            | jpi::GreaterOrEqual => {
                self.predicate(jsp, jsp.left().unwrap(), jsp.right(), jb, true, Pred::Cmp)
            }
            jpi::StartsWith => self.predicate(
                jsp,
                jsp.left().unwrap(),
                jsp.right(),
                jb,
                false,
                Pred::StartsWith,
            ),
            jpi::LikeRegex => {
                let Val::Regex { pattern, flags, .. } = &jsp.v else {
                    unreachable!()
                };
                let cflags = super::convert_regex_flags(*flags)?;
                let (w, _) = crate::regexp::mb2wchar(pattern.as_bytes(), false);
                let re = regex::Regex::new(&w, cflags).map_err(|e| {
                    error!(
                        sqlstate::INVALID_REGULAR_EXPRESSION,
                        "invalid regular expression: %s",
                        e.message()
                    )
                })?;
                self.predicate(jsp, jsp.arg().unwrap(), None, jb, false, Pred::Regex(&re))
            }
            jpi::Exists => {
                let arg = jsp.arg().unwrap();
                if !self.lax {
                    let mut vals = vec![];
                    let res = self.opt_unwrap_result_nothrow(arg, jb, false, &mut vals)?;
                    if res == R::Error {
                        return Ok(B::Unknown);
                    }
                    Ok(if vals.is_empty() { B::False } else { B::True })
                } else {
                    let t = self.throw_errors;
                    self.throw_errors = false;
                    // executeItemOptUnwrapResult with found = NULL
                    let r = self.exec(arg, jb, None);
                    self.throw_errors = t;
                    let res = r?;
                    if res == R::Error {
                        return Ok(B::Unknown);
                    }
                    Ok(if res == R::Ok { B::True } else { B::False })
                }
            }
            t => Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid boolean jsonpath item type: %d", t as i32
            )),
        }
    }

    fn nested_bool_item(&mut self, jsp: &Item, jb: &JV) -> Result<B> {
        let prev = std::mem::replace(&mut self.current, jb.clone());
        let r = self.bool_item(jsp, jb, false);
        self.current = prev;
        r
    }

    /// `executePredicate`.
    fn predicate(
        &mut self,
        pred: &Item,
        larg: &Item,
        rarg: Option<&Item>,
        jb: &JV,
        unwrap_right: bool,
        exec: Pred,
    ) -> Result<B> {
        let mut lseq = vec![];
        let mut rseq = vec![];
        let mut error = false;
        let mut found = false;
        'exit: {
            let res = self.opt_unwrap_result_nothrow(larg, jb, true, &mut lseq)?;
            if res == R::Error {
                error = true;
                break 'exit;
            }
            if let Some(r) = rarg {
                let res = self.opt_unwrap_result_nothrow(r, jb, unwrap_right, &mut rseq)?;
                if res == R::Error {
                    error = true;
                    break 'exit;
                }
            }
            for lval in &lseq {
                let rvals: Vec<Option<&JV>> = if rarg.is_some() {
                    rseq.iter().map(Some).collect()
                } else {
                    vec![None]
                };
                for rval in rvals {
                    let res = match &exec {
                        Pred::Cmp => {
                            compare_items(pred.t, lval, rval.unwrap(), self.use_tz, self.dt)?
                        }
                        Pred::StartsWith => starts_with(lval, rval.unwrap()),
                        Pred::Regex(re) => like_regex(re, lval)?,
                    };
                    if res == B::Unknown {
                        error = true;
                        if !self.lax {
                            found = false;
                            break 'exit;
                        }
                    } else if res == B::True {
                        found = true;
                        if self.lax {
                            break 'exit;
                        }
                    }
                }
            }
        }
        if found {
            return Ok(B::True);
        }
        if error {
            return Ok(B::Unknown);
        }
        Ok(B::False)
    }

    fn binary_arith(&mut self, jsp: &Item, jb: &JV, found: Found) -> Result<R> {
        let mut lseq = vec![];
        let mut rseq = vec![];
        let res = self.opt_unwrap_result(jsp.left().unwrap(), jb, true, &mut lseq)?;
        if res == R::Error {
            return Ok(res);
        }
        let res = self.opt_unwrap_result(jsp.right().unwrap(), jb, true, &mut rseq)?;
        if res == R::Error {
            return Ok(res);
        }
        let opname = operation_name(jsp.t);
        let l = match (lseq.len(), lseq.first()) {
            (1, Some(JV::Num(n))) => n.clone(),
            _ => ret_err!(
                self,
                error!(
                    sqlstate::SINGLETON_SQL_JSON_ITEM_REQUIRED,
                    "left operand of jsonpath operator %s is not a single numeric value", opname
                )
            ),
        };
        let r = match (rseq.len(), rseq.first()) {
            (1, Some(JV::Num(n))) => n.clone(),
            _ => ret_err!(
                self,
                error!(
                    sqlstate::SINGLETON_SQL_JSON_ITEM_REQUIRED,
                    "right operand of jsonpath operator %s is not a single numeric value", opname
                )
            ),
        };
        let v = match jsp.t {
            jpi::Add => crate::numeric_add(&l, &r),
            jpi::Sub => crate::numeric_sub(&l, &r),
            jpi::Mul => crate::numeric_mul(&l, &r),
            jpi::Div => crate::numeric_div(&l, &r),
            _ => crate::numeric_mod(&l, &r),
        };
        let v = match v {
            Ok(v) => v,
            Err(e) if self.throw_errors => return Err(e),
            Err(_) => return Ok(R::Error),
        };
        if jsp.next.is_none() && found.is_none() {
            return Ok(R::Ok);
        }
        self.next_item(jsp.next(), &JV::Num(v), found)
    }

    fn unary_arith(&mut self, jsp: &Item, jb: &JV, mut found: Found) -> Result<R> {
        let mut seq = vec![];
        let jper = self.opt_unwrap_result(jsp.arg().unwrap(), jb, true, &mut seq)?;
        if jper == R::Error {
            return Ok(jper);
        }
        let mut jper = R::NotFound;
        let next = jsp.next();
        for val in seq {
            let JV::Num(n) = &val else {
                if found.is_none() && next.is_none() {
                    continue;
                }
                ret_err!(
                    self,
                    error!(
                        sqlstate::SQL_JSON_NUMBER_NOT_FOUND,
                        "operand of unary jsonpath operator %s is not a numeric value",
                        operation_name(jsp.t)
                    )
                );
            };
            if found.is_none() && next.is_none() {
                return Ok(R::Ok);
            }
            let v = if jsp.t == jpi::Minus {
                JV::Num(crate::numeric_uminus(n))
            } else {
                val.clone()
            };
            let r = self.next_item(next, &v, found.as_deref_mut())?;
            if r == R::Error {
                return Ok(r);
            }
            if r == R::Ok {
                jper = R::Ok;
                if found.is_none() {
                    return Ok(jper);
                }
            }
        }
        Ok(jper)
    }

    fn string_method(&mut self, jsp: &Item, jb: &JV, found: Found) -> Result<R> {
        let opname = operation_name(jsp.t);
        let Some(s) = jb.str() else {
            ret_err!(
                self,
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "jsonpath item method .%s() can only be applied to a string", opname
                )
            );
        };
        let b = s.as_bytes();
        let out: Vec<u8> = match jsp.t {
            jpi::StrReplace => crate::replace_text(
                b,
                jsp.left().unwrap().str().as_bytes(),
                jsp.right().unwrap().str().as_bytes(),
            )?,
            // DirectFunctionCall1Coll(lower/upper/initcap, DEFAULT_COLLATION_OID)
            jpi::StrLower => self
                .dt
                .case_mode
                .convert(b, crate::unicode_case::Kind::Lower),
            jpi::StrUpper => self
                .dt
                .case_mode
                .convert(b, crate::unicode_case::Kind::Upper),
            jpi::StrInitcap => self
                .dt
                .case_mode
                .convert(b, crate::unicode_case::Kind::Title),
            jpi::StrLtrim | jpi::StrRtrim | jpi::StrBtrim => match jsp.arg() {
                Some(a) => {
                    let set = a.str().as_bytes();
                    match jsp.t {
                        jpi::StrLtrim => crate::ltrim(b, set, false).to_vec(),
                        jpi::StrRtrim => crate::rtrim(b, set, false).to_vec(),
                        _ => crate::btrim(b, set, false).to_vec(),
                    }
                }
                None => match jsp.t {
                    jpi::StrLtrim => crate::ltrim1(b).to_vec(),
                    jpi::StrRtrim => crate::rtrim1(b),
                    _ => crate::btrim1(b).to_vec(),
                },
            },
            _ => {
                let from = jsp.left().unwrap().str().as_bytes().to_vec();
                let Val::Num(nv) = &jsp.right().unwrap().v else {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "invalid jsonpath item type for .split_part()"
                    ));
                };
                let Ok(n) = crate::numeric_int4(nv) else {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "field position of jsonpath item method .%s() is out of range for type integer",
                            opname
                        )
                    );
                };
                if n == 0 {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "field position of jsonpath item method .%s() must not be zero", opname
                        )
                    );
                }
                crate::split_part(b, &from, n)?.to_vec()
            }
        };
        let next = jsp.next();
        if next.is_none() && found.is_none() {
            return Ok(R::Ok);
        }
        let s = String::from_utf8_lossy(&out).into_owned();
        self.next_item(next, &JV::Str(s), found)
    }

    fn keyvalue(&mut self, jsp: &Item, jb: &JV, mut found: Found) -> Result<R> {
        let mut res = R::NotFound;
        let b = match jb {
            JV::Bin(b) if b.is_object() => b.clone(),
            _ => ret_err!(
                self,
                error!(
                    sqlstate::SQL_JSON_OBJECT_NOT_FOUND,
                    "jsonpath item method .%s() can only be applied to an object",
                    operation_name(jsp.t)
                )
            ),
        };
        if b.count() == 0 {
            return Ok(R::NotFound);
        }
        let next = jsp.next();
        let base_off = match &self.base.0 {
            Some(base) if Arc::ptr_eq(&base.buf, &b.buf) => base.off as i64,
            _ => 0,
        };
        let id = (b.off as i64 - base_off) + self.base.1 as i64 * 10_000_000_000;
        let idval = Jv::Numeric(crate::int8_numeric(id));
        for (k, v) in b.pairs()? {
            res = R::Ok;
            if next.is_none() && found.is_none() {
                break;
            }
            let obj = Jv::Object(vec![
                ("id".to_string(), idval.clone()),
                ("key".to_string(), Jv::String(k)),
                ("value".to_string(), v.to_jv()?),
            ]);
            let o = JV::Bin(Bin::root(jsonb::encode(&obj)?.into()));
            let id = self.last_generated_object_id;
            self.last_generated_object_id += 1;
            let base = self.set_base(&o, id);
            let r = self.next_item(next, &o, found.as_deref_mut());
            self.base = base;
            res = r?;
            if res == R::Error {
                return Ok(res);
            }
            if res == R::Ok && found.is_none() {
                break;
            }
        }
        Ok(res)
    }

    fn append_bool(&mut self, jsp: &Item, found: Found, res: B) -> Result<R> {
        let next = jsp.next();
        if next.is_none() && found.is_none() {
            return Ok(R::Ok);
        }
        let v = match res {
            B::Unknown => JV::Null,
            b => JV::Bool(b == B::True),
        };
        self.next_item(next, &v, found)
    }

    /// `getJsonPathItem`.
    fn get_item(&mut self, it: &Item) -> Result<JV> {
        Ok(match &it.v {
            _ if it.t == jpi::Null => JV::Null,
            Val::Bool(b) => JV::Bool(*b),
            Val::Num(n) => JV::Num(n.clone()),
            Val::Str(s) if it.t == jpi::String => JV::Str(s.clone()),
            Val::Str(name) => return self.variable(name),
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected jsonpath item type"
                ));
            }
        })
    }

    /// `getJsonPathVariable`.
    fn variable(&mut self, name: &str) -> Result<JV> {
        let missing = || {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "could not find jsonpath variable \"%s\"", name
            )
        };
        match self.vars {
            Vars::None => Err(missing()),
            Vars::Jsonb(buf) => {
                let root = Bin::root(buf.clone());
                let Some(c) = root.get_key(name)? else {
                    return Err(missing());
                };
                let v = JV::from_child(c);
                self.set_base(&JV::Bin(root), 1);
                Ok(v)
            }
            Vars::List(list) => {
                let Some(pos) = list.iter().position(|v| v.name == name) else {
                    return Err(missing());
                };
                let var = &list[pos];
                let v = match &var.value {
                    None => JV::Null,
                    Some(d) => item_from_datum(d, var.typ, var.typmod, self.dt.encoding)?,
                };
                self.set_base(&v, pos as i32 + 1);
                Ok(v)
            }
        }
    }

    fn datetime_method(&mut self, jsp: &Item, jb: &JV, found: Found) -> Result<R> {
        let opname = operation_name(jsp.t);
        let Some(s) = jb.str() else {
            ret_err!(
                self,
                error!(
                    sqlstate::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION,
                    "jsonpath item method .%s() can only be applied to a string", opname
                )
            );
        };
        let s = s.to_string();
        let mut res = R::NotFound;
        let mut time_precision: i32 = -1;
        let parsed;
        if jsp.t == jpi::Datetime
            && let Some(a) = jsp.arg()
        {
            match crate::formatting::parse_datetime(&s, a.str(), true, self.dt) {
                Ok(p) => {
                    res = R::Ok;
                    parsed = Some(p);
                }
                Err(e) if self.throw_errors => return Err(e),
                Err(_) => {
                    res = R::Error;
                    parsed = None;
                }
            }
        } else {
            if jsp.t != jpi::Datetime
                && jsp.t != jpi::Date
                && let Some(a) = jsp.arg()
            {
                let Val::Num(n) = &a.v else {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "invalid jsonpath item type for %s argument", opname
                    ));
                };
                match crate::numeric_int4(n) {
                    Ok(p) => time_precision = p,
                    Err(_) => ret_err!(
                        self,
                        error!(
                            sqlstate::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION,
                            "time precision of jsonpath item method .%s() is out of range for type integer",
                            opname
                        )
                    ),
                }
            }
            const FMT: [&str; 13] = [
                "yyyy-mm-dd",
                "HH24:MI:SS.USTZ",
                "HH24:MI:SSTZ",
                "HH24:MI:SS.US",
                "HH24:MI:SS",
                "yyyy-mm-dd HH24:MI:SS.USTZ",
                "yyyy-mm-dd HH24:MI:SSTZ",
                "yyyy-mm-dd\"T\"HH24:MI:SS.USTZ",
                "yyyy-mm-dd\"T\"HH24:MI:SSTZ",
                "yyyy-mm-dd HH24:MI:SS.US",
                "yyyy-mm-dd HH24:MI:SS",
                "yyyy-mm-dd\"T\"HH24:MI:SS.US",
                "yyyy-mm-dd\"T\"HH24:MI:SS",
            ];
            let mut p = None;
            for f in FMT {
                if let Ok(v) = crate::formatting::parse_datetime(&s, f, true, self.dt) {
                    p = Some(v);
                    res = R::Ok;
                    break;
                }
            }
            if p.is_none() {
                if jsp.t == jpi::Datetime {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION,
                            "%s format is not recognized: \"%s\"", "datetime", s
                        )
                        .hint(
                            "Use a datetime template argument to specify the input data format.",
                            vec![]
                        )
                    );
                } else {
                    ret_err!(
                        self,
                        error!(
                            sqlstate::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION,
                            "%s format is not recognized: \"%s\"", opname, s
                        )
                    );
                }
            }
            parsed = p;
        }
        let Some((mut value, mut typid, mut typmod, mut tz)) = parsed else {
            return Ok(res);
        };
        let not_recognized = |t: &str| {
            error!(
                sqlstate::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION,
                "%s format is not recognized: \"%s\"", t, s
            )
        };
        let use_tz = self.use_tz;
        let need_tz = |a: &str, b: &str| -> Result<()> {
            if !use_tz {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot convert value from %s to %s without time zone usage", a, b
                )
                .hint("Use *_tz() function for time zone support.", vec![]));
            }
            Ok(())
        };
        use crate::datetime::date::*;
        use crate::datetime::timestamp::*;
        use typoid::*;
        let cfg = self.dt;
        match jsp.t {
            jpi::Datetime => {}
            jpi::Date => {
                value = match typid {
                    DATE => value,
                    TIME | TIMETZ => ret_err!(self, not_recognized("date")),
                    TIMESTAMP => Datum::from_i32(timestamp_date(value.as_i64())?),
                    _ => {
                        need_tz("timestamptz", "date")?;
                        Datum::from_i32(timestamptz_date(value.as_i64(), cfg)?)
                    }
                };
                typid = DATE;
            }
            jpi::Time => {
                value = match typid {
                    DATE => ret_err!(self, not_recognized("time")),
                    TIME => value,
                    TIMETZ => {
                        need_tz("timetz", "time")?;
                        Datum::from_i64(timetz_time(TimeTz::from_bytes(value.as_bytes())))
                    }
                    TIMESTAMP => Datum::from_i64(timestamp_time(value.as_i64())?.unwrap_or(0)),
                    _ => {
                        need_tz("timestamptz", "time")?;
                        Datum::from_i64(timestamptz_time(value.as_i64(), cfg)?.unwrap_or(0))
                    }
                };
                if time_precision != -1 {
                    let (p, w) = anytime_typmod_check(false, time_precision)?;
                    self.warn(w);
                    value = Datum::from_i64(adjust_time_for_typmod(value.as_i64(), p));
                    typmod = p;
                }
                typid = TIME;
            }
            jpi::TimeTz => {
                value = match typid {
                    DATE | TIMESTAMP => ret_err!(self, not_recognized("time_tz")),
                    TIME => {
                        need_tz("time", "timetz")?;
                        time_timetz(value.as_i64(), cfg)?.datum()
                    }
                    TIMETZ => value,
                    _ => match timestamptz_timetz(value.as_i64(), cfg)? {
                        Some(t) => t.datum(),
                        None => value,
                    },
                };
                if time_precision != -1 {
                    let (p, w) = anytime_typmod_check(true, time_precision)?;
                    self.warn(w);
                    let mut t = TimeTz::from_bytes(value.as_bytes());
                    t.time = adjust_time_for_typmod(t.time, p);
                    value = t.datum();
                    typmod = p;
                }
                typid = TIMETZ;
            }
            jpi::Timestamp => {
                value = match typid {
                    DATE => Datum::from_i64(date2timestamp(value.as_i32())?),
                    TIME | TIMETZ => ret_err!(self, not_recognized("timestamp")),
                    TIMESTAMP => value,
                    _ => {
                        need_tz("timestamptz", "timestamp")?;
                        Datum::from_i64(timestamptz2timestamp(value.as_i64(), cfg)?)
                    }
                };
                if time_precision != -1 {
                    let (p, w) = anytimestamp_typmod_check(false, time_precision)?;
                    self.warn(w);
                    let mut t = value.as_i64();
                    if adjust_timestamp_for_typmod(&mut t, p).is_err() {
                        ret_err!(
                            self,
                            error!(
                                sqlstate::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION,
                                "time precision of jsonpath item method .%s() is invalid", opname
                            )
                        );
                    }
                    value = Datum::from_i64(t);
                    typmod = p;
                }
                typid = TIMESTAMP;
            }
            _ => {
                // timestamp_tz
                value = match typid {
                    DATE => {
                        need_tz("date", "timestamptz")?;
                        let (y, m, d) = crate::datetime::j2date(
                            value.as_i32() + crate::datetime::POSTGRES_EPOCH_JDATE,
                        );
                        let mut tm = crate::datetime::Tm {
                            year: y,
                            mon: m,
                            mday: d,
                            ..Default::default()
                        };
                        tz = crate::datetime::parse::determine_timezone_offset(
                            &mut tm,
                            &cfg.timezone,
                        );
                        Datum::from_i64(date_timestamptz(value.as_i32(), cfg)?)
                    }
                    TIME | TIMETZ => ret_err!(self, not_recognized("timestamp_tz")),
                    TIMESTAMP => {
                        need_tz("timestamp", "timestamptz")?;
                        if let Ok((mut tm, _, _)) =
                            crate::datetime::timestamp2tm(value.as_i64(), None)
                        {
                            tz = crate::datetime::parse::determine_timezone_offset(
                                &mut tm,
                                &cfg.timezone,
                            );
                        }
                        Datum::from_i64(timestamp2timestamptz(value.as_i64(), cfg)?)
                    }
                    _ => value,
                };
                if time_precision != -1 {
                    let (p, w) = anytimestamp_typmod_check(true, time_precision)?;
                    self.warn(w);
                    let mut t = value.as_i64();
                    if adjust_timestamp_for_typmod(&mut t, p).is_err() {
                        ret_err!(
                            self,
                            error!(
                                sqlstate::INVALID_ARGUMENT_FOR_SQL_JSON_DATETIME_FUNCTION,
                                "time precision of jsonpath item method .%s() is invalid", opname
                            )
                        );
                    }
                    value = Datum::from_i64(t);
                    typmod = p;
                }
                typid = TIMESTAMPTZ;
            }
        }
        if res == R::Error {
            return Ok(res);
        }
        let next = jsp.next();
        if next.is_none() && found.is_none() {
            return Ok(res);
        }
        let v = JV::Dt(Datetime {
            typ: typid,
            typmod,
            value,
            tz,
        });
        self.next_item(next, &v, found)
    }
}

enum Pred<'a> {
    Cmp,
    StartsWith,
    Regex(&'a regex::Regex),
}

fn starts_with(whole: &JV, initial: &JV) -> B {
    let (Some(w), Some(i)) = (whole.str(), initial.str()) else {
        return B::Unknown;
    };
    if w.as_bytes().starts_with(i.as_bytes()) {
        B::True
    } else {
        B::False
    }
}

fn like_regex(re: &regex::Regex, s: &JV) -> Result<B> {
    let Some(s) = s.str() else {
        return Ok(B::Unknown);
    };
    let (w, _) = crate::regexp::mb2wchar(s.as_bytes(), false);
    let m = re.is_match(&w).map_err(|e| {
        error!(
            sqlstate::INVALID_REGULAR_EXPRESSION,
            "regular expression failed: %s",
            e.message()
        )
    })?;
    Ok(if m { B::True } else { B::False })
}

/// `compareItems`.
fn compare_items(op: u8, a: &JV, b: &JV, use_tz: bool, cfg: &DateTimeConfig) -> Result<B> {
    if a.code() != b.code() {
        if matches!(a, JV::Null) || matches!(b, JV::Null) {
            return Ok(if op == jpi::NotEqual {
                B::True
            } else {
                B::False
            });
        }
        return Ok(B::Unknown);
    }
    let cmp: i32 = match (a, b) {
        (JV::Null, JV::Null) => 0,
        (JV::Bool(x), JV::Bool(y)) => x.cmp(y) as i32,
        (JV::Num(x), JV::Num(y)) => crate::numeric_cmp(x, y) as i32,
        (JV::Str(x), JV::Str(y)) => {
            if op == jpi::Equal {
                return Ok(if x == y { B::True } else { B::False });
            }
            crate::memcmp(x.as_bytes(), y.as_bytes())
        }
        (JV::Dt(x), JV::Dt(y)) => match compare_datetime(x, y, use_tz, cfg)? {
            None => return Ok(B::Unknown),
            Some(c) => c,
        },
        _ => return Ok(B::Unknown),
    };
    let r = match op {
        jpi::Equal => cmp == 0,
        jpi::NotEqual => cmp != 0,
        jpi::Less => cmp < 0,
        jpi::Greater => cmp > 0,
        jpi::LessOrEqual => cmp <= 0,
        _ => cmp >= 0,
    };
    Ok(if r { B::True } else { B::False })
}

/// `compareDatetime`: `None` for uncomparable types.
fn compare_datetime(
    a: &Datetime,
    b: &Datetime,
    use_tz: bool,
    cfg: &DateTimeConfig,
) -> Result<Option<i32>> {
    use crate::datetime::date::*;
    use crate::datetime::timestamp::timestamp_cmp_timestamptz_internal;
    use typoid::*;
    let need_tz = |x: &str, y: &str| -> Result<()> {
        if !use_tz {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot convert value from %s to %s without time zone usage", x, y
            )
            .hint("Use *_tz() function for time zone support.", vec![]));
        }
        Ok(())
    };
    let o = |x: std::cmp::Ordering| Some(x as i32);
    let (v1, v2) = (&a.value, &b.value);
    Ok(match (a.typ, b.typ) {
        (DATE, DATE) => o(date_cmp(v1.as_i32(), v2.as_i32())),
        (DATE, TIMESTAMP) => o(date_cmp_timestamp(v1.as_i32(), v2.as_i64())),
        (DATE, TIMESTAMPTZ) => {
            need_tz("date", "timestamptz")?;
            o(date_cmp_timestamptz(v1.as_i32(), v2.as_i64(), cfg))
        }
        (TIME, TIME) => o(time_cmp(v1.as_i64(), v2.as_i64())),
        (TIME, TIMETZ) => {
            need_tz("time", "timetz")?;
            o(timetz_cmp(
                time_timetz(v1.as_i64(), cfg)?,
                TimeTz::from_bytes(v2.as_bytes()),
            ))
        }
        (TIMETZ, TIME) => {
            need_tz("time", "timetz")?;
            o(timetz_cmp(
                TimeTz::from_bytes(v1.as_bytes()),
                time_timetz(v2.as_i64(), cfg)?,
            ))
        }
        (TIMETZ, TIMETZ) => o(timetz_cmp(
            TimeTz::from_bytes(v1.as_bytes()),
            TimeTz::from_bytes(v2.as_bytes()),
        )),
        (TIMESTAMP, DATE) => o(date_cmp_timestamp(v2.as_i32(), v1.as_i64()).reverse()),
        (TIMESTAMP, TIMESTAMP) | (TIMESTAMPTZ, TIMESTAMPTZ) => o(v1.as_i64().cmp(&v2.as_i64())),
        (TIMESTAMP, TIMESTAMPTZ) => {
            need_tz("timestamp", "timestamptz")?;
            o(timestamp_cmp_timestamptz_internal(
                v1.as_i64(),
                v2.as_i64(),
                cfg,
            ))
        }
        (TIMESTAMPTZ, DATE) => {
            need_tz("date", "timestamptz")?;
            o(date_cmp_timestamptz(v2.as_i32(), v1.as_i64(), cfg).reverse())
        }
        (TIMESTAMPTZ, TIMESTAMP) => {
            need_tz("timestamp", "timestamptz")?;
            o(timestamp_cmp_timestamptz_internal(v2.as_i64(), v1.as_i64(), cfg).reverse())
        }
        _ => None,
    })
}

/// `JsonItemFromDatum` for built-in types.
pub fn item_from_datum(d: &Datum, typ: Oid, typmod: i32, enc: &'static str) -> Result<JV> {
    use typoid::*;
    Ok(match typ {
        BOOL => JV::Bool(d.as_bool()),
        NUMERIC => JV::Num(d.as_bytes().to_vec()),
        INT2 => JV::Num(crate::int8_numeric(d.as_i16() as i64)),
        INT4 => JV::Num(crate::int8_numeric(d.as_i32() as i64)),
        INT8 => JV::Num(crate::int8_numeric(d.as_i64())),
        FLOAT4 => JV::Num(crate::float4_numeric(d.as_f32())?),
        FLOAT8 => JV::Num(crate::float8_numeric(d.as_f64())?),
        TEXT | VARCHAR | BPCHAR => JV::Str(String::from_utf8_lossy(d.as_bytes()).into_owned()),
        NAME => JV::Str(String::from_utf8_lossy(crate::text::name_str(d.as_bytes())).into_owned()),
        DATE | TIME | TIMETZ | TIMESTAMP | TIMESTAMPTZ => JV::Dt(Datetime {
            typ,
            typmod,
            value: d.clone(),
            tz: 0,
        }),
        JSONB => JV::root(d.as_arc().cloned().unwrap_or_else(|| Arc::from(Vec::new())))?,
        JSON => {
            let b = crate::jsonb::jsonb_in(
                std::str::from_utf8(d.as_bytes()).unwrap_or(""),
                crate::json::lex::DEFAULT_MAX_STACK_KB,
                enc,
            )?;
            JV::root(b.into())?
        }
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "could not convert value of type %s to jsonpath",
                typ.to_string()
            ));
        }
    })
}

/// `executeJsonPath`: runs `path` over the jsonb datum bytes `json`.
pub fn execute(
    path: &JsonPath,
    vars: &Vars,
    json: Arc<[u8]>,
    throw_errors: bool,
    result: Option<&mut Vec<JV>>,
    use_tz: bool,
    cfg: &DateTimeConfig,
) -> Result<R> {
    let root = JV::root(json)?;
    let nvars = match vars {
        Vars::None => 0,
        Vars::Jsonb(b) => {
            if !Bin::root(b.clone()).is_object() {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "\"vars\" argument is not an object"
                )
                .detail(
                    "Jsonpath parameters should be encoded as key-value pairs of \"vars\" object.",
                    vec![],
                ));
            }
            1
        }
        Vars::List(l) => l.len() as i32,
    };
    let mut cx = Cx {
        vars,
        current: root.clone(),
        root,
        base: (None, 0),
        last_generated_object_id: 1 + nvars,
        innermost_array_size: -1,
        lax: path.lax,
        ignore_structural_errors: path.lax,
        throw_errors,
        use_tz,
        dt: cfg,
        depth: 0,
        max_depth: crate::json::lex::depth_for_kb(cfg.max_stack_depth_kb).max(64) as usize,
    };
    let jb = cx.root.clone();
    if !cx.lax && result.is_none() {
        let deep = crate::jsonb::deep_bytes(match &cx.root {
            JV::Bin(b) => b.buf.len(),
            _ => 0,
        });
        let mut vals = vec![];
        let res = crate::json::lex::maybe_deep(deep, || cx.exec(&path.expr, &jb, Some(&mut vals)))?;
        if res == R::Error {
            return Ok(res);
        }
        return Ok(if vals.is_empty() { R::NotFound } else { R::Ok });
    }
    let deep = crate::jsonb::deep_bytes(match &cx.root {
        JV::Bin(b) => b.buf.len(),
        _ => 0,
    });
    crate::json::lex::maybe_deep(deep, || cx.exec(&path.expr, &jb, result))
}

fn buf(d: &Datum) -> Arc<[u8]> {
    d.as_arc().cloned().unwrap_or_else(|| Arc::from(Vec::new()))
}

fn vars_of(v: Option<&Datum>) -> Vars {
    match v {
        None => Vars::None,
        Some(d) => Vars::Jsonb(buf(d)),
    }
}

/// `jsonb_path_exists[_tz]` / `@?` (`vars` = None): NULL on a suppressed
/// error.
pub fn path_exists(
    jb: &Datum,
    jp: &Datum,
    vars: Option<&Datum>,
    silent: bool,
    tz: bool,
    cfg: &DateTimeConfig,
) -> Result<Option<bool>> {
    let p = super::decode(jp.as_bytes())?;
    let res = execute(&p, &vars_of(vars), buf(jb), !silent, None, tz, cfg)?;
    Ok(match res {
        R::Error => None,
        r => Some(r == R::Ok),
    })
}

/// `jsonb_path_match[_tz]` / `@@`.
pub fn path_match(
    jb: &Datum,
    jp: &Datum,
    vars: Option<&Datum>,
    silent: bool,
    tz: bool,
    cfg: &DateTimeConfig,
) -> Result<Option<bool>> {
    let p = super::decode(jp.as_bytes())?;
    let mut found = vec![];
    execute(
        &p,
        &vars_of(vars),
        buf(jb),
        !silent,
        Some(&mut found),
        tz,
        cfg,
    )?;
    if found.len() == 1 {
        match &found[0] {
            JV::Bool(b) => return Ok(Some(*b)),
            JV::Null => return Ok(None),
            _ => {}
        }
    }
    if !silent {
        return Err(error!(
            sqlstate::SINGLETON_SQL_JSON_ITEM_REQUIRED,
            "single boolean result is expected"
        ));
    }
    Ok(None)
}

/// `jsonb_path_query[_tz]` rows.
pub fn path_query(
    jb: &Datum,
    jp: &Datum,
    vars: &Datum,
    silent: bool,
    tz: bool,
    cfg: &DateTimeConfig,
) -> Result<Vec<Jv>> {
    let p = super::decode(jp.as_bytes())?;
    let mut found = vec![];
    execute(
        &p,
        &vars_of(Some(vars)),
        buf(jb),
        !silent,
        Some(&mut found),
        tz,
        cfg,
    )?;
    found.iter().map(JV::to_jv).collect()
}

/// `jsonb_path_query_array[_tz]`.
pub fn path_query_array(
    jb: &Datum,
    jp: &Datum,
    vars: &Datum,
    silent: bool,
    tz: bool,
    cfg: &DateTimeConfig,
) -> Result<Jv> {
    Ok(Jv::Array(path_query(jb, jp, vars, silent, tz, cfg)?))
}

/// `jsonb_path_query_first[_tz]`.
pub fn path_query_first(
    jb: &Datum,
    jp: &Datum,
    vars: &Datum,
    silent: bool,
    tz: bool,
    cfg: &DateTimeConfig,
) -> Result<Option<Jv>> {
    let p = super::decode(jp.as_bytes())?;
    let mut found = vec![];
    execute(
        &p,
        &vars_of(Some(vars)),
        buf(jb),
        !silent,
        Some(&mut found),
        tz,
        cfg,
    )?;
    found.first().map(JV::to_jv).transpose()
}

/// `JsonWrapper` of `JSON_QUERY`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wrapper {
    None,
    Unspec,
    Conditional,
    Unconditional,
}

/// `JsonPathExists` (`JSON_EXISTS`): `Err` only when `error` is None
/// (errors raised); with `error` given, sets it instead.
pub fn sql_json_exists(
    jb: &Datum,
    jp: &JsonPath,
    vars: &[Var],
    error: Option<&mut bool>,
    cfg: &DateTimeConfig,
) -> Result<bool> {
    let vars = Vars::List(vars.to_vec());
    let res = execute(jp, &vars, buf(jb), error.is_none(), None, true, cfg)?;
    if let Some(e) = error
        && res == R::Error
    {
        *e = true;
    }
    Ok(res == R::Ok)
}

/// `JsonPathQuery` (`JSON_QUERY`): Ok(None) = empty (`*empty`).
pub fn sql_json_query(
    jb: &Datum,
    jp: &JsonPath,
    wrapper: Wrapper,
    vars: &[Var],
    error: Option<&mut bool>,
    column_name: Option<&str>,
    cfg: &DateTimeConfig,
) -> Result<Option<Jv>> {
    let vars = Vars::List(vars.to_vec());
    let mut found = vec![];
    let res = execute(
        jp,
        &vars,
        buf(jb),
        error.is_none(),
        Some(&mut found),
        true,
        cfg,
    )?;
    if res == R::Error {
        if let Some(e) = error {
            *e = true;
        }
        return Ok(None);
    }
    let wrap = match wrapper {
        _ if found.is_empty() => false,
        Wrapper::None | Wrapper::Unspec => false,
        Wrapper::Unconditional => true,
        Wrapper::Conditional => found.len() > 1,
    };
    if wrap {
        return Ok(Some(wrap_items(&found)?));
    }
    if found.len() > 1 {
        if let Some(e) = error {
            *e = true;
            return Ok(None);
        }
        let hint = "Use the WITH WRAPPER clause to wrap SQL/JSON items into an array.";
        return Err(match column_name {
            Some(c) => error!(
                sqlstate::MORE_THAN_ONE_SQL_JSON_ITEM,
                "JSON path expression for column \"%s\" must return single item when no wrapper is requested",
                c
            )
            .hint(hint, vec![]),
            None => error!(
                sqlstate::MORE_THAN_ONE_SQL_JSON_ITEM,
                "JSON path expression in JSON_QUERY must return single item when no wrapper is requested"
            )
            .hint(hint, vec![]),
        });
    }
    found.first().map(JV::to_jv).transpose()
}

/// `JsonPathValue` (`JSON_VALUE`): the scalar, `Ok(None)` for empty or
/// a JSON null (`empty` says which).
pub fn sql_json_value(
    jb: &Datum,
    jp: &JsonPath,
    vars: &[Var],
    error: Option<&mut bool>,
    empty: &mut bool,
    column_name: Option<&str>,
    cfg: &DateTimeConfig,
) -> Result<Option<Jv>> {
    let vars = Vars::List(vars.to_vec());
    let mut found = vec![];
    let res = execute(
        jp,
        &vars,
        buf(jb),
        error.is_none(),
        Some(&mut found),
        true,
        cfg,
    )?;
    if res == R::Error {
        if let Some(e) = error {
            *e = true;
        }
        *empty = false;
        return Ok(None);
    }
    *empty = found.is_empty();
    if *empty {
        return Ok(None);
    }
    let scalar_err = |code| match column_name {
        Some(c) => error!(
            code,
            "JSON path expression for column \"%s\" must return single scalar item", c
        ),
        None => error!(
            code,
            "JSON path expression in JSON_VALUE must return single scalar item"
        ),
    };
    if found.len() > 1 {
        if let Some(e) = error {
            *e = true;
            return Ok(None);
        }
        return Err(scalar_err(sqlstate::MORE_THAN_ONE_SQL_JSON_ITEM));
    }
    let v = found[0].to_jv()?;
    if !v.is_scalar() {
        if let Some(e) = error {
            *e = true;
            return Ok(None);
        }
        return Err(scalar_err(sqlstate::SQL_JSON_SCALAR_REQUIRED));
    }
    if v == Jv::Null {
        return Ok(None);
    }
    Ok(Some(v))
}
