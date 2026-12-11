//! SQL/JSON constructors and `IS JSON`: the `JsonConstructorExpr` and
//! `JsonIsPredicate` parts of executor/execExprInterp.c
//! (`ExecEvalJsonConstructor`, `ExecEvalJsonIsPredicate`).

use super::ExecCx;
use super::expr::ExprState;
use super::jsonfuncs::Hooks;
use super::typeio;
use crate::nodes::JsonCtorType;
use errors::Result;
use parser::ast::JsonValueType;
use storage::Oid;
use types::Datum;
use types::json as tj;
use types::json::lex::Tok;
use types::jsonb;

const MAX_STACK_KB: i32 = 2048;

/// A compiled `JsonConstructorExpr`.
pub struct JsonCtor {
    pub ctype: JsonCtorType,
    pub jsonb: bool,
    pub absent_on_null: bool,
    pub unique: bool,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
    pub func: Option<ExprState>,
    pub coercion: Option<ExprState>,
}

/// A compiled `JsonIsPredicate`.
pub struct JsonIs {
    pub arg: ExprState,
    pub item_type: JsonValueType,
    pub unique_keys: bool,
    pub base_type: Oid,
}

fn text(s: String) -> Datum {
    Datum::from_bytes(s.into_bytes())
}

impl JsonCtor {
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let res = match &self.func {
            Some(f) => f.eval(row, cx, case)?,
            None => self.build(row, cx, case)?,
        };
        match &self.coercion {
            Some(c) => c.eval(row, cx, Some(&res)),
            None => Ok(res),
        }
    }

    fn build(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let vals = self
            .args
            .iter()
            .map(|a| a.eval(row, cx, case))
            .collect::<Result<Vec<_>>>()?;
        let h = Hooks(&cx.io);
        let any: Vec<tj::AnyArg> = self
            .argtypes
            .iter()
            .copied()
            .zip(vals.iter().cloned())
            .collect();
        let jb = |v: &jsonb::Jv| jsonb::to_datum(v).map(Some);
        Ok(match self.ctype {
            JsonCtorType::Array if self.jsonb => {
                jb(&tj::jsonb_build_array(&any, self.absent_on_null, &h)?)?
            }
            JsonCtorType::Array => Some(text(tj::json_build_array(&any, self.absent_on_null, &h)?)),
            JsonCtorType::Object if self.jsonb => jb(&tj::jsonb_build_object(
                &any,
                self.absent_on_null,
                self.unique,
                &h,
            )?)?,
            JsonCtorType::Object => Some(text(tj::json_build_object(
                &any,
                self.absent_on_null,
                self.unique,
                &h,
            )?)),
            JsonCtorType::Scalar => match &vals[0] {
                None => None,
                Some(d) if self.jsonb => jb(&tj::to_jsonb(d, self.argtypes[0], &h)?)?,
                Some(d) => Some(text(tj::to_json(d, self.argtypes[0], &h)?)),
            },
            JsonCtorType::Parse => match &vals[0] {
                None => None,
                Some(d) => {
                    let s = String::from_utf8_lossy(d.as_bytes());
                    if self.jsonb {
                        jb(&jsonb::parse(&s, true, MAX_STACK_KB, cx.io.cat.encoding())?)?
                    } else {
                        tj::json_validate(&s, true, true)?;
                        Some(d.clone())
                    }
                }
            },
            // Serialize, and a plain JSON(): the first argument is the value.
            _ => vals.into_iter().next().flatten(),
        })
    }
}

impl JsonIs {
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        // A NULL document gives NULL (the step leaves resnull set).
        let Some(js) = self.arg.eval(row, cx, case)? else {
            return Ok(None);
        };
        let res = if self.base_type == types::typoid::JSONB {
            let v = jsonb::from_datum(&js)?;
            match self.item_type {
                JsonValueType::Any => true,
                JsonValueType::Object => matches!(v, jsonb::Jv::Object(_)),
                JsonValueType::Array => matches!(v, jsonb::Jv::Array(_)),
                JsonValueType::Scalar => v.is_scalar(),
            }
        } else {
            let s = String::from_utf8_lossy(js.as_bytes());
            let mut res = match self.item_type {
                JsonValueType::Any => true,
                t => match tj::json_get_first_token(&s, false)? {
                    Tok::ObjectStart => t == JsonValueType::Object,
                    Tok::ArrayStart => t == JsonValueType::Array,
                    Tok::String | Tok::Number | Tok::True | Tok::False | Tok::Null => {
                        t == JsonValueType::Scalar
                    }
                    _ => false,
                },
            };
            if res && (self.unique_keys || self.base_type == types::typoid::TEXT) {
                res = tj::json_validate(&s, self.unique_keys, false)?;
            }
            res
        };
        Ok(Some(Datum::from_bool(res)))
    }
}

// ---- JSON_EXISTS / JSON_QUERY / JSON_VALUE ---------------------------------

use crate::nodes::{Expr, JsonExpr};
use errors::{error, sqlstate};
use parser::ast::{JsonBehaviorType as B, JsonExprOp as Op, JsonWrapper};
use types::jsonb::Jv;
use types::jsonpath::exec as jpe;

/// A compiled `JsonBehavior`.
pub struct Behavior {
    btype: B,
    expr: Option<ExprState>,
    coerce: bool,
}

/// A compiled `JsonExpr` (`JsonExprState`).
pub struct JsonExprState {
    op: Op,
    column_name: Option<String>,
    formatted: ExprState,
    path: ExprState,
    passing: Vec<(String, Oid, ExprState)>,
    rettype: Oid,
    rettypmod: i32,
    on_empty: Option<Behavior>,
    on_error: Option<Behavior>,
    use_io: bool,
    use_json: bool,
    wrapper: JsonWrapper,
    omit_quotes: bool,
}

pub fn compile_json_expr(
    cat: &catalog::CatalogSnapshot,
    j: &JsonExpr,
    c: &dyn Fn(&Expr) -> Result<ExprState>,
) -> Result<JsonExprState> {
    let beh = |b: &Option<crate::nodes::JsonBehavior>| -> Result<Option<Behavior>> {
        b.as_ref()
            .map(|b| {
                Ok(Behavior {
                    btype: b.btype,
                    expr: b.expr.as_ref().map(c).transpose()?,
                    coerce: b.coerce,
                })
            })
            .transpose()
    };
    Ok(JsonExprState {
        op: j.op,
        column_name: j.column_name.clone(),
        formatted: c(&j.formatted_expr)?,
        path: c(&j.path_spec)?,
        passing: j
            .passing_names
            .iter()
            .zip(&j.passing_values)
            .map(|(n, v)| Ok((n.clone(), cat.base_type(v.typ()), c(v)?)))
            .collect::<Result<_>>()?,
        rettype: j.returning.typid,
        rettypmod: j.returning.typmod,
        on_empty: beh(&j.on_empty)?,
        on_error: beh(&j.on_error)?,
        use_io: j.use_io_coercion,
        use_json: j.use_json_coercion,
        wrapper: j.wrapper,
        omit_quotes: j.omit_quotes,
    })
}

const BEHAVIOR_NAMES: [&str; 9] = [
    "NULL",
    "ERROR",
    "EMPTY",
    "TRUE",
    "FALSE",
    "UNKNOWN",
    "EMPTY ARRAY",
    "EMPTY OBJECT",
    "DEFAULT",
];

/// A PASSING variable. Like `JsonItemFromDatum` (jsonpath_exec.c), a value of a
/// string-category type it doesn't know uses the type's output function.
pub(super) fn passing_var(
    cx: &ExecCx,
    name: &str,
    typ: Oid,
    value: Option<Datum>,
) -> Result<jpe::Var> {
    use types::typoid::{BPCHAR, NAME, TEXT, VARCHAR};
    let (mut typ, mut value) = (typ, value);
    if let Some(d) = &value
        && !matches!(typ, TEXT | VARCHAR | BPCHAR | NAME)
        && cx
            .io
            .cat
            .typ(typ)
            .is_some_and(|t| t.typcategory == b'S' && t.typtype == b'b')
    {
        value = Some(Datum::from_bytes(
            typeio::output(&cx.io, typ, d)?.into_bytes(),
        ));
        typ = TEXT;
    }
    Ok(jpe::Var {
        name: name.to_string(),
        typ,
        typmod: -1,
        value,
    })
}

impl JsonExprState {
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let doc = self.formatted.eval(row, cx, case)?;
        let path = self.path.eval(row, cx, case)?;
        let mut vars = Vec::new();
        for (name, typ, e) in &self.passing {
            vars.push(passing_var(cx, name, *typ, e.eval(row, cx, case)?)?);
        }
        let io = &cx.io;
        let throw = self.on_error.as_ref().is_none_or(|b| b.btype == B::Error);
        let mut error = false;
        let mut empty = false;
        let mut value: Option<Datum> = None;
        // A coercion error is soft unless ON ERROR is ERROR.
        let soft = |r: Result<Option<Datum>>, error: &mut bool| -> Result<Option<Datum>> {
            match r {
                // ponytail: only errsave-style errors are soft in stock; a domain
                // CHECK that divides by zero is a hard error, the one hard case seen
                Err(e) if !throw && e.code != errors::sqlstate::DIVISION_BY_ZERO => {
                    *error = true;
                    Ok(None)
                }
                r => r,
            }
        };
        let (Some(doc), Some(path)) = (doc, path) else {
            // No evaluation, but the NULL still meets a domain's constraints.
            if self.use_json {
                let r = typeio::input_null(io, self.rettype).map(|_| None);
                soft(r, &mut error)?;
            }
            if error {
                let b = self.on_error.as_ref().expect("ON ERROR");
                return self.behavior(b, "ON ERROR", row, cx, case);
            }
            return Ok(None);
        };
        let jp = types::jsonpath::decode(path.as_bytes())?;
        match self.op {
            Op::Exists => {
                let mut flag = false;
                let ex = jpe::sql_json_exists(
                    &doc,
                    &jp,
                    &vars,
                    if throw { None } else { Some(&mut flag) },
                    io.dt,
                )?;
                error = flag;
                if !error {
                    let r = self.exists_value(io, ex);
                    value = soft(r, &mut error)?;
                }
            }
            Op::Query => {
                let mut flag = false;
                let jv = jpe::sql_json_query(
                    &doc,
                    &jp,
                    match self.wrapper {
                        JsonWrapper::None => jpe::Wrapper::None,
                        JsonWrapper::Unspec => jpe::Wrapper::Unspec,
                        JsonWrapper::Conditional => jpe::Wrapper::Conditional,
                        JsonWrapper::Unconditional => jpe::Wrapper::Unconditional,
                    },
                    &vars,
                    if throw { None } else { Some(&mut flag) },
                    self.column_name.as_deref(),
                    io.dt,
                )?;
                error = flag;
                match jv {
                    None => empty = !error,
                    Some(v) => {
                        let r = if self.use_json {
                            super::jsonfuncs::json_populate_type(
                                io,
                                &v,
                                self.rettype,
                                self.rettypmod,
                                self.omit_quotes,
                            )
                        } else {
                            jsonb::to_datum(&v).map(Some)
                        };
                        value = soft(r, &mut error)?;
                    }
                }
            }
            Op::Value => {
                let mut flag = false;
                let jv = jpe::sql_json_value(
                    &doc,
                    &jp,
                    &vars,
                    if throw { None } else { Some(&mut flag) },
                    &mut empty,
                    self.column_name.as_deref(),
                    io.dt,
                )?;
                error = flag;
                if let Some(v) = jv
                    && !error
                    && !empty
                {
                    let is_json =
                        matches!(self.rettype, types::typoid::JSON | types::typoid::JSONB);
                    let r = if is_json {
                        typeio::input(io, self.rettype, &jsonb::to_string(&v), self.rettypmod)
                            .map(Some)
                    } else if self.use_json {
                        super::jsonfuncs::json_populate_type(
                            io,
                            &v,
                            self.rettype,
                            self.rettypmod,
                            true,
                        )
                    } else {
                        item_string(io, &v).and_then(|s| {
                            if self.use_io {
                                typeio::input(io, self.rettype, &s, self.rettypmod).map(Some)
                            } else {
                                Ok(Some(text(s)))
                            }
                        })
                    };
                    value = soft(r, &mut error)?;
                }
            }
            Op::Table => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized SQL/JSON expression op %d", 3
                ));
            }
        }
        if !error && !empty && value.is_none() && self.use_json {
            let r = typeio::input_null(io, self.rettype).map(|_| None);
            soft(r, &mut error)?;
        }
        if empty {
            match &self.on_empty {
                Some(b) if b.btype != B::Error => {
                    return self.behavior(b, "ON EMPTY", row, cx, case);
                }
                None if !throw => {
                    let b = self.on_error.as_ref().expect("ON ERROR");
                    return self.behavior(b, "ON ERROR", row, cx, case);
                }
                _ => {}
            }
            return Err(match &self.column_name {
                Some(c) => error!(
                    sqlstate::NO_SQL_JSON_ITEM,
                    "no SQL/JSON item found for specified path of column \"%s\"", c
                ),
                None => error!(
                    sqlstate::NO_SQL_JSON_ITEM,
                    "no SQL/JSON item found for specified path"
                ),
            });
        }
        if error {
            let b = self.on_error.as_ref().expect("ON ERROR");
            return self.behavior(b, "ON ERROR", row, cx, case);
        }
        Ok(value)
    }

    /// A JSON_EXISTS answer in the RETURNING type.
    fn exists_value(&self, io: &super::typeio::IoCx, ex: bool) -> Result<Option<Datum>> {
        if !self.use_json {
            return Ok(Some(Datum::from_bool(ex)));
        }
        if io.cat.base_type(self.rettype) == types::typoid::INT4 {
            let d = Datum::from_i32(ex as i32);
            super::expr::domain_check(io, self.rettype, Some(d.clone()))?;
            return Ok(Some(d));
        }
        super::jsonfuncs::json_populate_type(io, &Jv::Bool(ex), self.rettype, self.rettypmod, false)
    }

    /// The value of an ON EMPTY / ON ERROR behavior.
    fn behavior(
        &self,
        b: &Behavior,
        clause: &str,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let throw = self.on_error.as_ref().is_none_or(|b| b.btype == B::Error);
        let wrap = |e: errors::PgError| {
            if throw {
                return e;
            }
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "could not coerce %s expression (%s) to the RETURNING type",
                clause,
                BEHAVIOR_NAMES[b.btype as usize]
            )
            .detail("%s", errors::args![e.message.render()])
        };
        let v = match &b.expr {
            // A domain's check on the (cast) value is a soft error.
            Some(e) => e.eval(row, cx, case).map_err(|e| {
                if [
                    sqlstate::CHECK_VIOLATION,
                    sqlstate::NOT_NULL_VIOLATION,
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    sqlstate::STRING_DATA_RIGHT_TRUNCATION,
                ]
                .contains(&e.code)
                {
                    wrap(e)
                } else {
                    e
                }
            })?,
            None => None,
        };
        if !b.coerce {
            return Ok(v);
        }
        let io = &cx.io;
        let r = match &v {
            None => typeio::input_null(io, self.rettype).map(|_| None),
            Some(d) => jsonb::from_datum(d).and_then(|jv| {
                super::jsonfuncs::json_populate_type(
                    io,
                    &jv,
                    self.rettype,
                    self.rettypmod,
                    self.omit_quotes,
                )
            }),
        };
        r.map_err(wrap)
    }
}

/// `ExecGetJsonValueItemString`.
fn item_string(io: &super::typeio::IoCx, v: &Jv) -> Result<String> {
    Ok(match v {
        Jv::Bool(b) => (if *b { "t" } else { "f" }).to_string(),
        Jv::Datetime(d) => typeio::output(io, d.typ, &d.value)?,
        v => jsonb::unquote(v),
    })
}
