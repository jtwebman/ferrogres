//! json and jsonb built-ins that need the executor: converting SQL values
//! to JSON (`to_json`, `json_build_*`, the aggregates), the set-returning
//! functions, and the `populate_record` family. Matches
//! src/backend/utils/adt/json.c, jsonb.c, jsonfuncs.c, jsonpath_exec.c.

use super::funcs::{FnCx, Native, Rows};
use super::record;
use super::typeio::{self, IoCx};
use errors::{PgError, Result, error, sqlstate};
use storage::Oid;
use types::array::{Array, Elem};
use types::json::{self as tj, AnyArg, Cat, ToJsonHooks};
use types::jsonb::{self, Jv, funcs as jf};
use types::typoid;
use types::{DateTimeConfig, Datum, OutputConfig};

type Row = Vec<Option<Datum>>;

const JSON: Oid = typoid::JSON;
const JSONB: Oid = typoid::JSONB;
const RECORD: Oid = 2249;

/// [`ToJsonHooks`] over the session's catalog snapshot and settings.
pub struct Hooks<'a, 'b>(pub &'a IoCx<'b>);

impl ToJsonHooks for Hooks<'_, '_> {
    fn datetime(&self) -> &DateTimeConfig {
        self.0.dt
    }
    fn output_config(&self) -> OutputConfig {
        self.0.cfg
    }
    // json_categorize_type
    fn categorize(&self, typ: Oid, is_jsonb: bool) -> Cat {
        let cat = self.0.cat;
        let base = cat.base_type(typ);
        match tj::categorize_builtin(base, is_jsonb) {
            Cat::Other => {
                if cat.element_type(base) != 0 {
                    Cat::Array
                } else if cat.typ(base).is_some_and(|t| t.typtype == b'c') {
                    Cat::Composite
                } else if base >= 16384
                    && cat
                        .cast(base, JSON)
                        .is_some_and(|c| c.castmethod == b'f' && c.castfunc != 0)
                {
                    Cat::Cast
                } else {
                    Cat::Other
                }
            }
            c => c,
        }
    }
    fn output(&self, typ: Oid, d: &Datum) -> Result<String> {
        typeio::output(self.0, typ, d)
    }
    fn array(&self, d: &Datum) -> Result<Array> {
        let et = types::array::elemtype(d.as_bytes());
        let e = typeio::elem_info(self.0.cat, et)?;
        Array::decode(d.as_bytes(), &e)
    }
    fn composite(&self, _typ: Oid, d: &Datum) -> Result<Vec<(String, Oid, Option<Datum>)>> {
        let r = record::deform_io(self.0, d)?;
        Ok(r.desc
            .iter()
            .zip(r.vals)
            .enumerate()
            .filter(|(_, (a, _))| a.typid != 0)
            .map(|(i, (a, v))| {
                let n = if a.name.is_empty() {
                    format!("f{}", i + 1)
                } else {
                    a.name.clone()
                };
                (n, a.typid, v)
            })
            .collect())
    }
    fn cast_to_json(&self, typ: Oid, d: &Datum) -> Result<String> {
        let cat = self.0.cat;
        let c = cat.cast(cat.base_type(typ), JSON).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "no cast from type %u to json", typ
            )
        })?;
        // json_categorize_type: the cast function needs EXECUTE
        if let Some(env) = self.0.env
            && !env.superuser
            && !cat.object_aclcheck(
                catalog::PG_PROC_RELID,
                c.castfunc,
                env.role,
                catalog::ACL_EXECUTE,
            )
        {
            return Err(crate::aclchk::aclcheck_error(
                parser::ast::ObjectType::Function,
                cat.proc(c.castfunc).map_or("", |p| p.proname.as_str()),
            ));
        }
        let out = if super::expr::is_sql_impl(cat, c.castfunc) {
            super::sqlfunc::call_by_oid(self.0, c.castfunc, vec![Some(d.clone())])?
        } else {
            let (f, _) = super::expr::function_support(cat, c.castfunc)?;
            Some(f.call(std::slice::from_ref(d))?)
        };
        let out = out.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function %u returned NULL", c.castfunc
            )
        })?;
        Ok(String::from_utf8_lossy(out.as_bytes()).into_owned())
    }
}

fn text(s: impl Into<String>) -> Datum {
    Datum::from_bytes(s.into().into_bytes())
}

fn opt_text(s: Option<String>) -> Option<Datum> {
    s.map(text)
}

fn jb(v: &Jv) -> Result<Option<Datum>> {
    jsonb::to_datum(v).map(Some)
}

fn arg(a: &[Option<Datum>], i: usize) -> &Datum {
    a[i].as_ref().unwrap()
}

fn str_of(d: &Datum) -> &str {
    std::str::from_utf8(d.as_bytes()).unwrap_or("")
}

fn jv(a: &[Option<Datum>], i: usize) -> Result<Jv> {
    jsonb::from_datum(arg(a, i))
}

const TEXT_ELEM: Elem = Elem {
    typ: typoid::TEXT,
    len: -1,
    byval: false,
    align: b'i',
    delim: b',',
};

fn text_array(d: &Datum) -> Result<Array> {
    Array::decode(d.as_bytes(), &TEXT_ELEM)
}

/// The arguments of a variadic "any" call as (type, value) pairs; `None`
/// for a NULL `VARIADIC` array.
fn any_args(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Vec<AnyArg>>> {
    Ok(cx
        .variadic_args(a, 0)?
        .map(|(vals, types)| types.into_iter().zip(vals).collect()))
}

fn rows<I: IntoIterator<Item = Row>>(it: I) -> Result<Rows>
where
    I::IntoIter: 'static,
{
    Ok(Box::new(it.into_iter().map(Ok)))
}

/// The implementation of `prosrc`, if it lives here.
pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    Some(match prosrc {
        "to_json" => Scalar(|cx, a| {
            let h = Hooks(cx.io);
            Ok(Some(text(tj::to_json(arg(a, 0), cx.argtypes[0], &h)?)))
        }),
        "to_jsonb" => Scalar(|cx, a| {
            let h = Hooks(cx.io);
            jb(&tj::to_jsonb(arg(a, 0), cx.argtypes[0], &h)?)
        }),
        "row_to_json" | "row_to_json_pretty" => Scalar(|cx, a| {
            let pretty = a.get(1).is_some_and(|p| p.as_ref().unwrap().as_bool());
            let h = Hooks(cx.io);
            Ok(Some(text(tj::row_to_json(
                arg(a, 0),
                cx.argtypes[0],
                pretty,
                &h,
            )?)))
        }),
        "array_to_json" | "array_to_json_pretty" => Scalar(|cx, a| {
            let pretty = a.get(1).is_some_and(|p| p.as_ref().unwrap().as_bool());
            Ok(Some(text(tj::array_to_json(
                arg(a, 0),
                pretty,
                &Hooks(cx.io),
            )?)))
        }),
        "json_build_array" => Scalar(|cx, a| {
            let Some(args) = any_args(cx, a)? else {
                return Ok(None);
            };
            Ok(Some(text(tj::json_build_array(
                &args,
                false,
                &Hooks(cx.io),
            )?)))
        }),
        "json_build_object" => Scalar(|cx, a| {
            let Some(args) = any_args(cx, a)? else {
                return Ok(None);
            };
            Ok(Some(text(tj::json_build_object(
                &args,
                false,
                false,
                &Hooks(cx.io),
            )?)))
        }),
        "json_build_array_noargs" => Scalar(|_, _| Ok(Some(text("[]")))),
        "json_build_object_noargs" => Scalar(|_, _| Ok(Some(text("{}")))),
        "jsonb_build_array" => Scalar(|cx, a| {
            let Some(args) = any_args(cx, a)? else {
                return Ok(None);
            };
            jb(&tj::jsonb_build_array(&args, false, &Hooks(cx.io))?)
        }),
        "jsonb_build_object" => Scalar(|cx, a| {
            let Some(args) = any_args(cx, a)? else {
                return Ok(None);
            };
            jb(&tj::jsonb_build_object(&args, false, false, &Hooks(cx.io))?)
        }),
        "jsonb_build_array_noargs" => Scalar(|_, _| jb(&Jv::Array(vec![]))),
        "jsonb_build_object_noargs" => Scalar(|_, _| jb(&Jv::Object(vec![]))),
        "json_object" => Scalar(|_, a| {
            let pairs = tj::object_pairs_one(&text_array(arg(a, 0))?)?;
            Ok(Some(text(tj::json_object_text(&pairs))))
        }),
        "json_object_two_arg" => Scalar(|_, a| {
            let pairs = tj::object_pairs_two(&text_array(arg(a, 0))?, &text_array(arg(a, 1))?)?;
            Ok(Some(text(tj::json_object_text(&pairs))))
        }),
        "jsonb_object" => Scalar(|cx, a| {
            let pairs = tj::object_pairs_one(&text_array(arg(a, 0))?)?;
            jb(&tj::jsonb_object_from(pairs, cx.io.cat.encoding())?)
        }),
        "jsonb_object_two_arg" => Scalar(|cx, a| {
            let pairs = tj::object_pairs_two(&text_array(arg(a, 0))?, &text_array(arg(a, 1))?)?;
            jb(&tj::jsonb_object_from(pairs, cx.io.cat.encoding())?)
        }),
        // jsonpath_exec.c
        "jsonb_path_query" => Set(|cx, a| path_query(cx, a, false)),
        "jsonb_path_query_tz" => Set(|cx, a| path_query(cx, a, true)),
        // jsonfuncs.c
        "jsonb_each" => Set(|_, a| {
            let v = jv(a, 0)?;
            let kv = jf::each(&v, "jsonb_each")?;
            rows(
                kv.into_iter()
                    .map(|(k, v)| Ok(vec![Some(text(k)), jb(&v)?]))
                    .collect::<Result<Vec<Row>>>()?,
            )
        }),
        "jsonb_each_text" => Set(|_, a| {
            let kv = jf::each_text(&jv(a, 0)?)?;
            rows(
                kv.into_iter()
                    .map(|(k, v)| vec![Some(text(k)), opt_text(v)])
                    .collect::<Vec<Row>>(),
            )
        }),
        "json_each" | "json_each_text" => {
            if prosrc == "json_each" {
                Set(|_, a| json_each(a, false))
            } else {
                Set(|_, a| json_each(a, true))
            }
        }
        "jsonb_array_elements" => Set(|_, a| {
            let v = jf::array_elements(&jv(a, 0)?)?;
            rows(
                v.iter()
                    .map(|x| Ok(vec![jb(x)?]))
                    .collect::<Result<Vec<Row>>>()?,
            )
        }),
        "jsonb_array_elements_text" => Set(|_, a| {
            let v = jf::array_elements_text(&jv(a, 0)?)?;
            rows(
                v.into_iter()
                    .map(|x| vec![opt_text(x)])
                    .collect::<Vec<Row>>(),
            )
        }),
        "json_array_elements" => Set(|_, a| {
            let v = tj::funcs::array_elements(str_of(arg(a, 0)), false)?;
            rows(
                v.into_iter()
                    .map(|x| vec![opt_text(x)])
                    .collect::<Vec<Row>>(),
            )
        }),
        "json_array_elements_text" => Set(|_, a| {
            let v = tj::funcs::array_elements(str_of(arg(a, 0)), true)?;
            rows(
                v.into_iter()
                    .map(|x| vec![opt_text(x)])
                    .collect::<Vec<Row>>(),
            )
        }),
        "jsonb_object_keys" => Set(|_, a| {
            let v = jf::object_keys(&jv(a, 0)?)?;
            rows(
                v.into_iter()
                    .map(|k| vec![Some(text(k))])
                    .collect::<Vec<Row>>(),
            )
        }),
        "json_object_keys" => Set(|_, a| {
            let v = tj::funcs::object_keys(str_of(arg(a, 0)))?;
            rows(
                v.into_iter()
                    .map(|k| vec![Some(text(k))])
                    .collect::<Vec<Row>>(),
            )
        }),
        // populate_record_worker with soft errors: false instead of raising
        "jsonb_populate_record_valid" => Scalar(|cx, a| {
            let c2 = FnCx {
                io: cx.io,
                funcid: cx.funcid,
                argtypes: cx.argtypes,
                rettype: cx.argtypes[0],
                variadic: false,
                collation: cx.collation,
                coldefs: &[],
                scalar: true,
            };
            let ok = populate_record(&c2, a, true, true).is_ok_and(|mut r| r.all(|x| x.is_ok()));
            Ok(Some(Datum::from_bool(ok)))
        }),
        "json_populate_record" => Set(|cx, a| populate_record(cx, a, false, true)),
        "jsonb_populate_record" => Set(|cx, a| populate_record(cx, a, true, true)),
        "json_to_record" => Set(|cx, a| populate_record(cx, a, false, false)),
        "jsonb_to_record" => Set(|cx, a| populate_record(cx, a, true, false)),
        "json_populate_recordset" => Set(|cx, a| populate_recordset(cx, a, false, true)),
        "jsonb_populate_recordset" => Set(|cx, a| populate_recordset(cx, a, true, true)),
        "json_to_recordset" => Set(|cx, a| populate_recordset(cx, a, false, false)),
        "jsonb_to_recordset" => Set(|cx, a| populate_recordset(cx, a, true, false)),
        _ => return None,
    })
}

fn json_each(a: &[Option<Datum>], as_text: bool) -> Result<Rows> {
    let kv = tj::funcs::each(str_of(arg(a, 0)), as_text)?;
    rows(
        kv.into_iter()
            .map(|(k, v)| vec![Some(text(k)), opt_text(v)])
            .collect::<Vec<Row>>(),
    )
}

/// `jsonb_path_query[_tz]`.
fn path_query(cx: &FnCx, a: &[Option<Datum>], tz: bool) -> Result<Rows> {
    let silent = arg(a, 3).as_bool();
    let items =
        types::jsonpath::exec::path_query(arg(a, 0), arg(a, 1), arg(a, 2), silent, tz, cx.io.dt);
    super::typeio::drain_dt_warnings(cx.io);
    let items = items?;
    rows(
        items
            .iter()
            .map(|v| Ok(vec![jb(v)?]))
            .collect::<Result<Vec<Row>>>()?,
    )
}

// ---- aggregates ----------------------------------------------------------

/// Which json aggregate a transition function belongs to.
#[derive(Clone, Copy, Debug)]
pub struct AggKind {
    pub jsonb: bool,
    pub object: bool,
    pub absent_on_null: bool,
    pub unique: bool,
}

/// The transition function `prosrc` of a json aggregate.
pub fn agg_kind(prosrc: &str) -> Option<AggKind> {
    let (jsonb, rest) = match prosrc.strip_prefix("jsonb_") {
        Some(r) => (true, r),
        None => (false, prosrc.strip_prefix("json_")?),
    };
    let rest = rest.strip_suffix("_transfn")?;
    let (object, rest) = match rest.strip_prefix("object_agg") {
        Some(r) => (true, r),
        None => (false, rest.strip_prefix("agg")?),
    };
    let (unique, rest) = match rest.strip_prefix("_unique") {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let absent_on_null = match rest {
        "" => false,
        "_strict" => true,
        _ => return None,
    };
    Some(AggKind {
        jsonb,
        object,
        absent_on_null,
        unique,
    })
}

/// Whether `prosrc` is a json aggregate's final function.
pub fn is_agg_final(prosrc: &str) -> bool {
    matches!(
        prosrc,
        "json_agg_finalfn"
            | "json_object_agg_finalfn"
            | "jsonb_agg_finalfn"
            | "jsonb_object_agg_finalfn"
    )
}

/// A json aggregate's transition state (`None` before the first input).
#[derive(Clone)]
pub enum AggState {
    Json(tj::JsonAgg),
    JsonObject(tj::JsonObjectAgg),
    Jsonb(tj::JsonbAgg),
    JsonbObject(tj::JsonbObjectAgg),
}

/// The transition function on one input row's arguments (`types`: the
/// argument types).
pub fn agg_advance(
    k: AggKind,
    types: &[Oid],
    io: &IoCx,
    st: &mut Option<AggState>,
    a: &[Option<Datum>],
) -> Result<()> {
    let h = Hooks(io);
    let s = st.get_or_insert_with(|| match (k.jsonb, k.object) {
        (false, false) => AggState::Json(tj::JsonAgg::new(types[0], k.absent_on_null)),
        (false, true) => AggState::JsonObject(tj::JsonObjectAgg::new(
            types[0],
            types[1],
            k.absent_on_null,
            k.unique,
        )),
        (true, false) => AggState::Jsonb(tj::JsonbAgg::new(
            types[0],
            k.absent_on_null,
            io.cat.encoding(),
        )),
        (true, true) => AggState::JsonbObject(tj::JsonbObjectAgg::new(
            types[0],
            types[1],
            k.absent_on_null,
            k.unique,
            io.cat.encoding(),
        )),
    });
    match s {
        AggState::Json(s) => s.add(a[0].as_ref(), &h),
        AggState::Jsonb(s) => s.add(a[0].as_ref(), &h),
        AggState::JsonObject(s) => s.add(a[0].as_ref(), a[1].as_ref(), &h),
        AggState::JsonbObject(s) => s.add(a[0].as_ref(), a[1].as_ref(), &h),
    }
}

/// `s` if it fits a palloc.
fn sized<T: AsRef<[u8]>>(s: T) -> Result<T> {
    types::array::palloc_check(s.as_ref().len() + 4)?;
    Ok(s)
}

/// The final function.
pub fn agg_finish(st: Option<AggState>) -> Result<Option<Datum>> {
    Ok(match st {
        None => None,
        // (stock fails inside the aggregate's StringInfo, past the same limit)
        Some(AggState::Json(s)) => Some(text(sized(s.finish())?)),
        Some(AggState::JsonObject(s)) => Some(text(sized(s.finish())?)),
        Some(AggState::Jsonb(s)) => jb(&s.finish()?)?,
        Some(AggState::JsonbObject(s)) => jb(&s.finish()?)?,
    })
}

// ---- populate_record and friends ----------------------------------------

/// A JSON value being converted to a column value: json input keeps the
/// text of each value (as `JsValue` does), jsonb input is decoded.
enum Js {
    Raw(String),
    V(Jv),
}

fn param_err(msg: &'static str, funcname: &str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::INVALID_PARAMETER_VALUE,
        msg,
        errors::args![funcname],
    )
}

impl Js {
    fn is_null(&self) -> bool {
        match self {
            Js::Raw(s) => s.trim() == "null",
            Js::V(v) => matches!(v, Jv::Null),
        }
    }

    fn is_string(&self) -> bool {
        match self {
            Js::Raw(s) => s.trim_start().starts_with('"'),
            Js::V(v) => matches!(v, Jv::String(_)),
        }
    }

    fn is_array(&self) -> bool {
        match self {
            Js::Raw(s) => s.trim_start().starts_with('['),
            Js::V(v) => matches!(v, Jv::Array(_)),
        }
    }

    /// `JsValueToJsObject`: the (key, value) pairs of an object.
    fn object(&self, funcname: &str) -> Result<Vec<(String, Js)>> {
        match self {
            Js::Raw(s) => {
                let t = s.trim_start();
                if t.starts_with('{') {
                    Ok(tj::funcs::each(s, false)?
                        .into_iter()
                        .map(|(k, v)| (k, Js::Raw(v.unwrap_or_else(|| "null".into()))))
                        .collect())
                } else if t.starts_with('[') {
                    Err(param_err("cannot call %s on an array", funcname))
                } else {
                    // validates the text first, like the lexer
                    tj::json_validate(s, false, true)?;
                    Err(param_err("cannot call %s on a scalar", funcname))
                }
            }
            Js::V(Jv::Object(p)) => Ok(p
                .iter()
                .map(|(k, v)| (k.clone(), Js::V(v.clone())))
                .collect()),
            Js::V(Jv::Array(_)) => Err(param_err("cannot call %s on an array", funcname)),
            Js::V(_) => Err(param_err("cannot call %s on a scalar", funcname)),
        }
    }

    fn elements(&self) -> Result<Vec<Js>> {
        match self {
            Js::Raw(s) => Ok(tj::funcs::array_elements(s, false)?
                .into_iter()
                .map(|v| Js::Raw(v.unwrap_or_else(|| "null".into())))
                .collect()),
            Js::V(Jv::Array(a)) => Ok(a.iter().map(|v| Js::V(v.clone())).collect()),
            Js::V(_) => Ok(vec![]),
        }
    }
}

/// The unescaped value of a JSON string token.
fn unescape(tok: &str) -> Result<String> {
    match &jsonb::parse(tok.trim(), false, 2048, "UTF8")? {
        Jv::String(s) => Ok(s.clone()),
        _ => Ok(tok.to_string()),
    }
}

/// `populate_scalar`.
fn populate_scalar(io: &IoCx, typid: Oid, typmod: i32, js: &Js) -> Result<Option<Datum>> {
    let s = match js {
        Js::Raw(r) => {
            let t = r.trim();
            if t.starts_with('"') {
                let un = unescape(t)?;
                if typid == JSON || typid == JSONB {
                    let mut o = String::new();
                    tj::escape_json(&mut o, &un);
                    o
                } else {
                    un
                }
            } else {
                t.to_string()
            }
        }
        Js::V(v) => {
            if typid == JSONB {
                return jb(v);
            }
            match v {
                Jv::String(s) if typid != JSON => s.clone(),
                Jv::Bool(b) => b.to_string(),
                Jv::Numeric(n) => types::numeric_out(n),
                v => jsonb::to_string(v),
            }
        }
    };
    typeio::input(io, typid, &s, typmod).map(Some)
}

/// `populate_record_field`.
fn populate_field(
    io: &IoCx,
    typid: Oid,
    typmod: i32,
    colname: &str,
    js: &Js,
    default: Option<&Datum>,
) -> Result<Option<Datum>> {
    let cat = io.cat;
    let t = cat.typ(typid);
    if t.is_some_and(|t| t.typtype == b'd') {
        let t = t.unwrap();
        let r = if js.is_null() {
            None
        } else {
            populate_field(io, t.typbasetype, t.typtypmod, colname, js, None)?
        };
        super::expr::domain_check(io, typid, r.clone())?;
        return Ok(r);
    }
    if js.is_null() {
        return Ok(None);
    }
    let is_array = cat.element_type(typid) != 0;
    let is_comp = typid == RECORD || t.is_some_and(|t| t.typtype == b'c');
    if js.is_string() || !(is_array || is_comp) {
        return populate_scalar(io, typid, typmod, js);
    }
    if is_array {
        return populate_array(io, typid, typmod, colname, js);
    }
    populate_composite(io, typid, js, default).map(Some)
}

/// `json_populate_type` for a jsonb value (SQL/JSON coercion). With
/// `omit_quotes` a scalar string is taken without its quotes.
pub fn json_populate_type(
    io: &IoCx,
    v: &Jv,
    typid: Oid,
    typmod: i32,
    omit_quotes: bool,
) -> Result<Option<Datum>> {
    // populate_scalar sees a string without its quotes (OMIT QUOTES), or a
    // scalar as the text of its jsonb (a binary JsonbValue).
    if omit_quotes {
        return typeio::input(io, typid, &jsonb::unquote(v), typmod).map(Some);
    }
    if v.is_scalar() {
        let cat = io.cat;
        let base = cat.base_type(typid);
        if cat.element_type(base) != 0 {
            return Err(error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "expected JSON array"
            ));
        }
        if base == RECORD || cat.typ(base).is_some_and(|t| t.typtype == b'c') {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot call populate_composite on a scalar"
            ));
        }
        return typeio::input(io, typid, &jsonb::to_string(v), typmod).map(Some);
    }
    populate_field(io, typid, typmod, "", &Js::V(v.clone()), None)
}

fn malformed_array() -> PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "malformed JSON array"
    )
    .detail(
        "Multidimensional arrays must have sub-arrays with matching dimensions.",
        vec![],
    )
}

/// `populate_array`.
fn populate_array(
    io: &IoCx,
    typid: Oid,
    typmod: i32,
    colname: &str,
    js: &Js,
) -> Result<Option<Datum>> {
    let et = io.cat.element_type(typid);
    if !js.is_array() {
        return Err(
            error!(sqlstate::INVALID_TEXT_REPRESENTATION, "expected JSON array")
                .hint("See the value of key \"%s\".", errors::args![colname]),
        );
    }
    // The nesting depth is that of the first elements.
    let mut ndims = 1;
    let mut cur = js.elements()?;
    while cur.first().is_some_and(Js::is_array) {
        ndims += 1;
        cur = cur.remove(0).elements()?;
    }
    struct W<'a, 'b> {
        io: &'a IoCx<'b>,
        et: Oid,
        typmod: i32,
        colname: &'a str,
        dims: Vec<i32>,
        items: Vec<Option<Datum>>,
        path: Vec<i32>,
    }
    fn walk(w: &mut W, js: &Js, level: usize) -> Result<()> {
        let els = js.elements()?;
        let n = els.len() as i32;
        if w.dims[level] == -1 {
            w.dims[level] = n;
        } else if w.dims[level] != n {
            return Err(malformed_array());
        }
        for (i, e) in els.iter().enumerate() {
            w.path.truncate(level);
            w.path.push(i as i32);
            if level + 1 < w.dims.len() {
                if !e.is_array() {
                    let idx: String = w.path.iter().map(|i| format!("[{i}]")).collect();
                    return Err(error!(
                        sqlstate::INVALID_TEXT_REPRESENTATION,
                        "expected JSON array"
                    )
                    .hint(
                        "See the array element %s of key \"%s\".",
                        errors::args![idx.as_str(), w.colname],
                    ));
                }
                walk(w, e, level + 1)?;
            } else {
                let v = populate_field(w.io, w.et, w.typmod, w.colname, e, None)?;
                w.items.push(v);
            }
        }
        Ok(())
    }
    let mut w = W {
        io,
        et,
        typmod,
        colname,
        dims: vec![-1; ndims],
        items: Vec::new(),
        path: Vec::new(),
    };
    walk(&mut w, js, 0)?;
    let e = typeio::elem_info(io.cat, et)?;
    let empty = w.items.is_empty();
    let a = Array {
        elemtype: et,
        lbounds: vec![1; if empty { 0 } else { w.dims.len() }],
        dims: if empty { vec![] } else { w.dims },
        items: w.items,
    };
    a.build(&e).map(Some)
}

/// `populate_composite`: `defaultval` supplies the fields the JSON lacks.
fn populate_composite(io: &IoCx, typid: Oid, js: &Js, defaultval: Option<&Datum>) -> Result<Datum> {
    let fields = js.object("populate_composite")?;
    let row = RowDesc::of(io, typid, defaultval)?;
    populate_record_value(io, &row, defaultval, &fields)
}

/// The columns of the record being populated.
struct RowDesc {
    /// The composite type (or `record`) the result is formed as.
    typ: Oid,
    desc: Vec<storage::heap::Attr>,
    mods: Vec<i32>,
    /// The domain the result must satisfy, if the declared type was one.
    domain: Oid,
}

impl RowDesc {
    fn of(io: &IoCx, declared: Oid, base: Option<&Datum>) -> Result<RowDesc> {
        let cat = io.cat;
        let typ = cat.base_type(declared);
        let domain = if typ != declared { declared } else { 0 };
        if typ == RECORD {
            // The columns come from the value passed in.
            let d = base.ok_or_else(|| undetermined("populate_composite"))?;
            let mut desc = record::deform(cat, d)?.desc;
            for (i, a) in desc.iter_mut().enumerate() {
                if a.name.is_empty() {
                    a.name = format!("f{}", i + 1);
                }
            }
            let mods = vec![-1; desc.len()];
            return Ok(RowDesc {
                typ,
                desc,
                mods,
                domain,
            });
        }
        let desc = record::named_desc(cat, typ)?;
        let relid = cat.typ(typ).map_or(0, |t| t.typrelid);
        let mods = cat.columns(relid).iter().map(|a| a.atttypmod).collect();
        Ok(RowDesc {
            typ,
            desc,
            mods,
            domain,
        })
    }
}

fn undetermined(funcname: &str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::FEATURE_NOT_SUPPORTED,
        "could not determine row type for result of %s",
        errors::args![funcname],
    )
    .hint(
        "Provide a non-null record argument, or call the function in the FROM clause using a column definition list.",
        vec![],
    )
}

/// `populate_record`: a composite value from the object's fields.
fn populate_record_value(
    io: &IoCx,
    row: &RowDesc,
    defaultval: Option<&Datum>,
    fields: &[(String, Js)],
) -> Result<Datum> {
    if let Some(d) = defaultval
        && fields.is_empty()
    {
        return Ok(d.clone());
    }
    let cat = io.cat;
    let mut vals: Vec<Option<Datum>> = match defaultval {
        Some(d) => record::deform(cat, d)?.vals,
        None => vec![None; row.desc.len()],
    };
    let null = Js::V(Jv::Null);
    for (i, at) in row.desc.iter().enumerate() {
        if at.typid == 0 {
            vals[i] = None;
            continue;
        }
        let f = fields
            .iter()
            .rev()
            .find(|(k, _)| *k == at.name)
            .map(|x| &x.1);
        if defaultval.is_some() && f.is_none() {
            continue;
        }
        let cur = vals[i].clone();
        vals[i] = populate_field(
            io,
            at.typid,
            row.mods.get(i).copied().unwrap_or(-1),
            &at.name,
            f.unwrap_or(&null),
            cur.as_ref(),
        )?;
    }
    let d = record::form_as(cat, row.typ, &row.desc, &vals)?;
    if row.domain != 0 {
        super::expr::domain_check(io, row.domain, Some(d.clone()))?;
    }
    Ok(d)
}

/// The columns a record-returning call fills: the FROM item's column
/// definition list, or the columns of a record type.
enum Target {
    Coldefs(Vec<(String, Oid, i32)>),
    Row(RowDesc),
}

/// `get_record_type_from_argument` / `get_record_type_from_query`.
fn target(cx: &FnCx, funcname: &str, base: Option<&Datum>) -> Result<Target> {
    let io = cx.io;
    let cat = io.cat;
    if cx.rettype == RECORD
        && let Some(b) = base
    {
        let row = RowDesc::of(io, RECORD, Some(b))?;
        if !cx.coldefs.is_empty() {
            // the executor's check of the returned row against the query's
            let n = row.desc.len();
            if n != cx.coldefs.len() {
                let e = error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "function return row and query-specified return row do not match"
                );
                let args = errors::args![n as i32, cx.coldefs.len() as i32];
                return Err(if n == 1 {
                    e.detail(
                        "Returned row contains %d attribute, but query expects %d.",
                        args,
                    )
                } else {
                    e.detail(
                        "Returned row contains %d attributes, but query expects %d.",
                        args,
                    )
                });
            }
            for (i, (a, c)) in row.desc.iter().zip(cx.coldefs).enumerate() {
                if a.typid != c.1 {
                    let name = |t| crate::analyze::format_type_be(cat, io.sp, t);
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "function return row and query-specified return row do not match"
                    )
                    .detail(
                        "Returned type %s at ordinal position %d, but query expects %s.",
                        errors::args![name(a.typid), (i + 1) as i32, name(c.1)],
                    ));
                }
            }
        }
        return Ok(Target::Row(row));
    }
    if !cx.coldefs.is_empty() {
        return Ok(Target::Coldefs(cx.coldefs.to_vec()));
    }
    if cx.rettype == RECORD {
        return Err(undetermined(funcname));
    }
    RowDesc::of(io, cx.rettype, None).map(Target::Row)
}

fn input_js(a: &[Option<Datum>], i: usize, is_jsonb: bool) -> Result<Js> {
    let d = arg(a, i);
    Ok(if is_jsonb {
        Js::V(jsonb::from_datum(d)?)
    } else {
        Js::Raw(str_of(d).to_string())
    })
}

/// One output row for `fields`: the record's columns, or (`scalar`) the
/// record itself.
fn record_row(cx: &FnCx, t: &Target, base: Option<&Datum>, fields: &[(String, Js)]) -> Result<Row> {
    let io = cx.io;
    match t {
        Target::Coldefs(cols) => {
            let null = Js::V(Jv::Null);
            cols.iter()
                .map(|(name, typ, typmod)| {
                    let f = fields.iter().rev().find(|(k, _)| k == name).map(|x| &x.1);
                    populate_field(io, *typ, *typmod, name, f.unwrap_or(&null), None)
                })
                .collect()
        }
        Target::Row(row) => {
            let d = populate_record_value(io, row, base, fields)?;
            if cx.scalar {
                Ok(vec![Some(d)])
            } else {
                Ok(record::deform_io(io, &d)?.vals)
            }
        }
    }
}

/// The row for a NULL JSON argument: the base record, or NULL.
fn null_row(cx: &FnCx, t: &Target, base: Option<&Datum>) -> Result<Row> {
    let n = match t {
        Target::Coldefs(c) => c.len(),
        Target::Row(r) => r.desc.len(),
    };
    match (base, cx.scalar) {
        (Some(b), true) => Ok(vec![Some(b.clone())]),
        (None, true) => Ok(vec![None]),
        (Some(b), false) => Ok(record::deform_io(cx.io, b)?.vals),
        (None, false) => Ok(vec![None; n]),
    }
}

/// `json[b]_populate_record` (`have_base`) and `json[b]_to_record`.
fn populate_record(
    cx: &FnCx,
    a: &[Option<Datum>],
    is_jsonb: bool,
    have_base: bool,
) -> Result<Rows> {
    let funcname = match (is_jsonb, have_base) {
        (false, true) => "json_populate_record",
        (true, true) => "jsonb_populate_record",
        (false, false) => "json_to_record",
        (true, false) => "jsonb_to_record",
    };
    let base = if have_base { a[0].as_ref() } else { None };
    let t = target(cx, funcname, base)?;
    let ji = usize::from(have_base);
    let row = match &a[ji] {
        None => null_row(cx, &t, base)?,
        Some(_) => {
            let js = input_js(a, ji, is_jsonb)?;
            let fields = js.object("populate_composite")?;
            record_row(cx, &t, base, &fields)?
        }
    };
    rows([row])
}

/// `json[b]_populate_recordset` and `json[b]_to_recordset`.
fn populate_recordset(
    cx: &FnCx,
    a: &[Option<Datum>],
    is_jsonb: bool,
    have_base: bool,
) -> Result<Rows> {
    let funcname = match (is_jsonb, have_base) {
        (false, true) => "json_populate_recordset",
        (true, true) => "jsonb_populate_recordset",
        (false, false) => "json_to_recordset",
        (true, false) => "jsonb_to_recordset",
    };
    let base = if have_base { a[0].as_ref() } else { None };
    let t = target(cx, funcname, base)?;
    let ji = usize::from(have_base);
    if a[ji].is_none() {
        return rows(Vec::<Row>::new());
    }
    let js = input_js(a, ji, is_jsonb)?;
    let items: Vec<Js> = match &js {
        Js::Raw(s) => {
            let t = s.trim_start();
            if t.starts_with('{') {
                return Err(param_err("cannot call %s on an object", funcname));
            }
            if !t.starts_with('[') {
                tj::json_validate(s, false, true)?;
                return Err(param_err("cannot call %s on a scalar", funcname));
            }
            js.elements()?
        }
        Js::V(Jv::Array(_)) => js.elements()?,
        Js::V(_) => return Err(param_err("cannot call %s on a non-array", funcname)),
    };
    let mut out = Vec::new();
    for e in &items {
        let is_obj = match e {
            Js::Raw(s) => s.trim_start().starts_with('{'),
            Js::V(v) => matches!(v, Jv::Object(_)),
        };
        if !is_obj {
            if e.is_null() && !is_jsonb {
                // a JSON null element gives a row from the base record
                out.push(null_row(cx, &t, base)?);
                continue;
            }
            return Err(param_err(
                "argument of %s must be an array of objects",
                funcname,
            ));
        }
        let fields = e.object("populate_composite")?;
        out.push(record_row(cx, &t, base, &fields)?);
    }
    rows(out)
}

/// Functions that look their row type up once per call site (fn_extra) and
/// keep it, even if the type is altered by a later call's argument.
pub fn caches_rowtype(prosrc: &str) -> bool {
    matches!(
        prosrc,
        "json_populate_record"
            | "jsonb_populate_record"
            | "json_populate_recordset"
            | "jsonb_populate_recordset"
            | "json_to_record"
            | "jsonb_to_record"
            | "json_to_recordset"
            | "jsonb_to_recordset"
    )
}

/// Functions that give a whole record when called outside FROM.
pub fn forms_own_record(prosrc: &str) -> bool {
    matches!(
        prosrc,
        "json_populate_record"
            | "jsonb_populate_record"
            | "json_populate_recordset"
            | "jsonb_populate_recordset"
            | "array_unnest"
    )
}
