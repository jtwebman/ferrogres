//! SQL/XML: the `XmlExpr` evaluator (executor/execExprInterp.c
//! ExecEvalXmlExpr) and the xml functions of src/backend/utils/adt/xml.c.
//! Without the `xml` feature they fail as a server built without libxml
//! does (NO_XML_SUPPORT).

use super::ExecCx;
use super::expr::ExprState;
use super::funcs::{FnCx, Native};
#[cfg(not(feature = "xml"))]
use super::typeio::no_xml_support;
#[cfg(feature = "xml")]
use super::typeio::{self, IoCx};
use crate::nodes::XmlExpr;
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::Datum;

/// A compiled `XmlExpr`.
pub struct XmlState {
    pub x: XmlExpr,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
}

#[cfg(feature = "xml")]
fn text_of(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
}

#[cfg(feature = "xml")]
fn xml_datum(s: String) -> Datum {
    Datum::from_bytes(s.into_bytes())
}

#[cfg(feature = "xml")]
fn xmloption(o: parser::ast::XmlOptionType) -> xml::XmlOption {
    match o {
        parser::ast::XmlOptionType::Document => xml::XmlOption::Document,
        parser::ast::XmlOptionType::Content => xml::XmlOption::Content,
    }
}

/// Runs `f` with a warnings list, then hands the warnings to the session.
#[cfg(feature = "xml")]
pub(super) fn warn<T>(io: &IoCx, f: impl FnOnce(&mut Vec<errors::PgError>) -> T) -> T {
    let mut w = Vec::new();
    let r = f(&mut w);
    if !w.is_empty() {
        io.dt.warnings.lock().unwrap().extend(w);
        typeio::drain_dt_warnings(io);
    }
    r
}

/// matches src/backend/utils/adt/xml.c map_sql_value_to_xml_value
#[cfg(feature = "xml")]
pub fn map_sql_value_to_xml_value(io: &IoCx, d: &Datum, typ: Oid, escape: bool) -> Result<String> {
    use types::datetime::{date_not_finite, timestamp_not_finite};
    use types::typoid::*;
    let base = io.cat.base_type(typ);
    let elem = io.cat.element_type(base);
    if elem != 0 {
        let e = typeio::elem_info(io.cat, elem)?;
        let a = types::array::Array::decode(d.as_bytes(), &e)?;
        let mut buf = String::new();
        for v in a.items.iter().flatten() {
            buf.push_str("<element>");
            buf.push_str(&map_sql_value_to_xml_value(io, v, elem, true)?);
            buf.push_str("</element>");
        }
        return Ok(buf);
    }
    let infinite = |what| {
        if what == "date" {
            error!(sqlstate::DATETIME_VALUE_OUT_OF_RANGE, "date out of range")
                .detail("XML does not support infinite date values.", vec![])
        } else {
            error!(
                sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                "timestamp out of range"
            )
            .detail("XML does not support infinite timestamp values.", vec![])
        }
    };
    match base {
        BOOL => return Ok(if d.as_bool() { "true" } else { "false" }.into()),
        DATE if date_not_finite(d.as_i32()) => return Err(infinite("date")),
        TIMESTAMP | TIMESTAMPTZ if timestamp_not_finite(d.as_i64()) => {
            return Err(infinite("timestamp"));
        }
        DATE | TIMESTAMP | TIMESTAMPTZ => {
            return types::json::encode_datetime(d, base, None, io.dt);
        }
        BYTEA if io.dt.xmlbinary_hex => return Ok(xml::binhex(d.as_bytes())),
        BYTEA => return Ok(xml::base64(d.as_bytes())),
        _ => {}
    }
    let s = typeio::output(io, base, d)?;
    Ok(if base == XML || !escape {
        s
    } else {
        xml::escape_xml(&s)
    })
}

impl XmlState {
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let vals = (self.args.iter())
            .map(|a| a.eval(row, cx, case))
            .collect::<Result<Vec<_>>>()?;
        self.compute(&cx.io, vals)
    }

    #[cfg(not(feature = "xml"))]
    fn compute(&self, _: &super::typeio::IoCx, _: Vec<Option<Datum>>) -> Result<Option<Datum>> {
        Err(no_xml_support())
    }

    #[cfg(feature = "xml")]
    fn compute(&self, io: &IoCx, vals: Vec<Option<Datum>>) -> Result<Option<Datum>> {
        use parser::ast::XmlExprOp as O;
        let x = &self.x;
        let n = x.arg_names.len();
        let (named, plain) = vals.split_at(n);
        let (named_types, plain_types) = self.argtypes.split_at(n);
        Ok(match x.op {
            O::Concat => {
                let v: Vec<String> = plain.iter().flatten().map(text_of).collect();
                (!v.is_empty()).then(|| xml_datum(xml::concat(&v)))
            }
            O::Forest => {
                let mut buf = String::new();
                let mut any = false;
                for ((v, t), name) in named.iter().zip(named_types).zip(&x.arg_names) {
                    if let Some(v) = v {
                        let s = map_sql_value_to_xml_value(io, v, *t, true)?;
                        buf.push_str(&format!("<{name}>{s}</{name}>"));
                        any = true;
                    }
                }
                any.then(|| xml_datum(buf))
            }
            O::Element => {
                let mut attrs = Vec::with_capacity(n);
                for (v, t) in named.iter().zip(named_types) {
                    attrs.push(match v {
                        Some(v) => Some(map_sql_value_to_xml_value(io, v, *t, false)?),
                        None => None,
                    });
                }
                let mut content = Vec::new();
                for (v, t) in plain.iter().zip(plain_types) {
                    if let Some(v) = v {
                        content.push(map_sql_value_to_xml_value(io, v, *t, true)?);
                    }
                }
                let attrs: Vec<(&str, Option<&str>)> = (x.arg_names.iter())
                    .map(String::as_str)
                    .zip(attrs.iter().map(Option::as_deref))
                    .collect();
                Some(xml_datum(xml::element(
                    x.name.as_deref().unwrap_or(""),
                    &attrs,
                    &content,
                )))
            }
            O::Parse => {
                let (Some(data), Some(ws)) = (&plain[0], &plain[1]) else {
                    return Ok(None);
                };
                let s = text_of(data);
                warn(io, |w| {
                    xml::parse(&s, xmloption(x.xmloption), ws.as_bool(), w)
                })?;
                Some(data.clone())
            }
            O::Pi => {
                let (arg, isnull) = match plain.first() {
                    Some(Some(v)) => (Some(text_of(v)), false),
                    Some(None) => (None, true),
                    None => (None, false),
                };
                let target = x.name.as_deref().unwrap_or("");
                xml::pi(target, arg.as_deref(), isnull)?.map(xml_datum)
            }
            O::Root => {
                let Some(data) = &plain[0] else {
                    return Ok(None);
                };
                let version = plain[1].as_ref().map(text_of);
                let standalone = plain[2].as_ref().map_or(3, Datum::as_i32);
                Some(xml_datum(xml::root(
                    &text_of(data),
                    version.as_deref(),
                    standalone,
                )))
            }
            O::Serialize => {
                let Some(data) = &plain[0] else {
                    return Ok(None);
                };
                let s = text_of(data);
                let opt = xmloption(x.xmloption);
                Some(xml_datum(warn(io, |w| {
                    xml::serialize(&s, opt, x.indent, w)
                })?))
            }
            O::Document => {
                let Some(data) = &plain[0] else {
                    return Ok(None);
                };
                let s = text_of(data);
                Some(Datum::from_bool(warn(io, |w| xml::is_document(&s, w))))
            }
        })
    }
}

/// The xml functions of pg_proc, by `prosrc`.
pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        // binary compatible
        "xmltotext" => Scalar(|_, a| Ok(a[0].clone())),
        "xmlvalidate" => Scalar(|_, _| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "xmlvalidate is not implemented"
            ))
        }),
        // xmlconcat2 (XMLAGG's transition): NULLs are skipped
        "xmlconcat2" => Scalar(|cx, a| match (&a[0], &a[1]) {
            (None, b) => Ok(b.clone()),
            (a, None) => Ok(a.clone()),
            (Some(x), Some(y)) => concat2(cx, x, y),
        }),
        "texttoxml"
        | "xmlcomment"
        | "xmltext"
        | "xml_is_well_formed"
        | "xml_is_well_formed_document"
        | "xml_is_well_formed_content" => Scalar(native_fn(prosrc)?),
        _ => return None,
    })
}

#[cfg(not(feature = "xml"))]
fn concat2(_: &FnCx, _: &Datum, _: &Datum) -> Result<Option<Datum>> {
    Err(no_xml_support())
}

#[cfg(feature = "xml")]
fn concat2(_: &FnCx, x: &Datum, y: &Datum) -> Result<Option<Datum>> {
    Ok(Some(xml_datum(xml::concat(&[text_of(x), text_of(y)]))))
}

#[cfg(not(feature = "xml"))]
fn native_fn(_: &str) -> Option<super::funcs::ScalarFn> {
    Some(|_, _| Err(no_xml_support()))
}

#[cfg(feature = "xml")]
fn native_fn(prosrc: &str) -> Option<super::funcs::ScalarFn> {
    fn arg(a: &[Option<Datum>]) -> String {
        text_of(a[0].as_ref().expect("strict"))
    }
    fn well_formed(cx: &FnCx, a: &[Option<Datum>], opt: xml::XmlOption) -> Result<Option<Datum>> {
        let s = arg(a);
        Ok(Some(Datum::from_bool(warn(cx.io, |w| {
            xml::is_well_formed(&s, opt, w)
        }))))
    }
    Some(match prosrc {
        // texttoxml: xmlparse(data, xmloption, preserve whitespace)
        "texttoxml" => |cx, a| {
            let s = arg(a);
            let opt = if cx.io.dt.xmloption_document {
                xml::XmlOption::Document
            } else {
                xml::XmlOption::Content
            };
            warn(cx.io, |w| xml::parse(&s, opt, true, w))?;
            Ok(a[0].clone())
        },
        "xmlcomment" => |_, a| Ok(Some(xml_datum(xml::comment(&arg(a))?))),
        "xmltext" => |_, a| Ok(Some(xml_datum(xml::text(&arg(a))))),
        "xml_is_well_formed" => |cx, a| {
            let opt = if cx.io.dt.xmloption_document {
                xml::XmlOption::Document
            } else {
                xml::XmlOption::Content
            };
            well_formed(cx, a, opt)
        },
        "xml_is_well_formed_document" => |cx, a| well_formed(cx, a, xml::XmlOption::Document),
        "xml_is_well_formed_content" => |cx, a| well_formed(cx, a, xml::XmlOption::Content),
        _ => return None,
    })
}
