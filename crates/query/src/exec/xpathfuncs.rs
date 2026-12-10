//! xpath(), xpath_exists(), xmlexists() (src/backend/utils/adt/xml.c
//! xpath_internal) and XMLTABLE's row builder (xml.c XmlTableRoutine) on the
//! xml crate's XPath engine. Without the `xml` feature they fail as a server
//! built without libxml does.

use super::ExecCx;
use super::expr::{ExprState, Layout, Row, compile};
#[cfg(feature = "xml")]
use super::funcs::FnCx;
use super::funcs::Native;
use crate::nodes::{Expr, TableFunc, XmlTable};
#[cfg(feature = "xml")]
use errors::{Result, error, sqlstate};
#[cfg(feature = "xml")]
use types::Datum;

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        #[cfg(feature = "xml")]
        "xpath" => Scalar(|cx, a| {
            let (d, v) = xpath_internal(cx, a, true)?;
            let items = to_xml_array(cx.io, &d, v)?;
            let e = super::typeio::elem_info(cx.io.cat, types::typoid::XML)?;
            let arr = types::array::Array::from_items(types::typoid::XML, items);
            Ok(Some(arr.encode(&e)))
        }),
        #[cfg(feature = "xml")]
        "xpath_exists" => Scalar(|cx, a| exists(cx, a, true)),
        #[cfg(feature = "xml")]
        "xmlexists" => Scalar(|cx, a| exists(cx, a, false)),
        #[cfg(not(feature = "xml"))]
        "xpath" | "xpath_exists" | "xmlexists" => {
            Scalar(|_, _| Err(super::typeio::no_xml_support()))
        }
        _ => return None,
    })
}

#[cfg(feature = "xml")]
fn text(d: &Option<Datum>) -> String {
    String::from_utf8_lossy(d.as_ref().expect("strict").as_bytes()).into_owned()
}

/// The (prefix, URI) pairs of a namespace mapping array.
#[cfg(feature = "xml")]
fn namespaces(cx: &FnCx, a: &Datum) -> Result<Vec<(Option<String>, Option<String>)>> {
    let e = super::typeio::elem_info(cx.io.cat, types::typoid::TEXT)?;
    let arr = types::array::Array::decode(a.as_bytes(), &e)?;
    if arr.ndim() == 0 {
        return Ok(Vec::new());
    }
    if arr.ndim() != 2 || arr.dims[1] != 2 {
        return Err(error!(
            sqlstate::DATA_EXCEPTION,
            "invalid array for XML namespace mapping"
        )
        .detail(
            "The array must be two-dimensional with length of the second axis equal to 2.",
            vec![],
        ));
    }
    let s = |d: &Option<Datum>| {
        d.as_ref()
            .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
    };
    Ok(arr.items.chunks(2).map(|p| (s(&p[0]), s(&p[1]))).collect())
}

/// matches xml.c xpath_internal: the document and the XPath result.
#[cfg(feature = "xml")]
fn xpath_internal(
    cx: &FnCx,
    a: &[Option<Datum>],
    with_ns: bool,
) -> Result<(xml::xpath::XDoc, xml::xpath::Value)> {
    let ns = match a.get(2) {
        Some(Some(n)) if with_ns => namespaces(cx, n)?,
        _ => Vec::new(),
    };
    let expr = text(&a[0]);
    if expr.is_empty() {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_XQUERY,
            "empty XPath expression"
        ));
    }
    let data = text(&a[1]);
    let doc = super::xmlfuncs::warn(cx.io, |w| xml::xpath::parse_xpath_input(&data, w))?;
    let mut pairs = Vec::with_capacity(ns.len());
    for (p, u) in ns {
        let (Some(p), Some(u)) = (p, u) else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "neither namespace name nor URI may be null"
            ));
        };
        pairs.push((p, u));
    }
    let v = xml::xpath::compile(&expr)?.eval(&doc, &pairs, xml::xpath::XNode::Node(0))?;
    Ok((doc, v))
}

#[cfg(feature = "xml")]
fn exists(cx: &FnCx, a: &[Option<Datum>], with_ns: bool) -> Result<Option<Datum>> {
    let (_, v) = xpath_internal(cx, a, with_ns)?;
    let found = !matches!(v, xml::xpath::Value::Nodes(n) if n.is_empty());
    Ok(Some(Datum::from_bool(found)))
}

/// matches xml.c xml_xpathobjtoxmlarray
#[cfg(feature = "xml")]
fn to_xml_array(
    io: &super::typeio::IoCx,
    d: &xml::xpath::XDoc,
    v: xml::xpath::Value,
) -> Result<Vec<Option<Datum>>> {
    use xml::xpath::Value as V;
    let one = |s: String| Ok(vec![Some(Datum::from_bytes(s.into_bytes()))]);
    match v {
        V::Nodes(n) => Ok(n
            .into_iter()
            .map(|m| Some(Datum::from_bytes(d.node_xml(m).into_bytes())))
            .collect()),
        V::Bool(b) => one(if b { "true" } else { "false" }.into()),
        V::Num(n) => one(super::xmlfuncs::map_sql_value_to_xml_value(
            io,
            &Datum::from_f64(n),
            types::typoid::FLOAT8,
            true,
        )?),
        V::Str(s) => one(xml::escape_xml(&s)),
    }
}

/// One XMLTABLE column.
pub struct XmlCol {
    name: String,
    #[cfg_attr(not(feature = "xml"), allow(dead_code))]
    typ: storage::Oid,
    #[cfg_attr(not(feature = "xml"), allow(dead_code))]
    typmod: i32,
    path: Option<ExprState>,
    def: Option<ExprState>,
    notnull: bool,
}

/// A compiled XMLTABLE (the XmlTableRoutine of xml.c driven as
/// nodeTableFuncscan.c does).
#[cfg_attr(not(feature = "xml"), allow(dead_code))]
pub struct XmlTableState {
    doc: ExprState,
    ns: Vec<(Option<String>, ExprState)>,
    row: ExprState,
    cols: Vec<XmlCol>,
    ordinalitycol: i32,
}

pub fn compile_xmltable(
    cat: &catalog::CatalogSnapshot,
    tf: &TableFunc,
    x: &XmlTable,
    layout: &Layout,
) -> errors::Result<XmlTableState> {
    let c = |e: &Expr| compile(cat, e, layout);
    let opt = |e: &Option<Expr>| e.as_ref().map(c).transpose();
    Ok(XmlTableState {
        doc: c(&tf.docexpr)?,
        ns: (x.ns_names.iter().cloned())
            .zip(x.ns_uris.iter().map(c))
            .map(|(n, e)| Ok((n, e?)))
            .collect::<errors::Result<_>>()?,
        row: c(&x.rowexpr)?,
        cols: (0..tf.colnames.len())
            .map(|i| {
                Ok(XmlCol {
                    name: tf.colnames[i].clone(),
                    typ: tf.coltypes[i],
                    typmod: tf.coltypmods[i],
                    path: opt(&x.colexprs[i])?,
                    def: opt(&x.coldefexprs[i])?,
                    notnull: x.notnulls[i],
                })
            })
            .collect::<errors::Result<_>>()?,
        ordinalitycol: x.ordinalitycol,
    })
}

impl XmlTableState {
    #[cfg(not(feature = "xml"))]
    pub fn rows(&self, _: &Row, _: &ExecCx) -> errors::Result<Vec<Row>> {
        // XmlTableInitOpaque runs before anything is evaluated
        Err(super::typeio::no_xml_support())
    }

    /// matches nodeTableFuncscan.c tfuncFetchRows, tfuncInitialize and
    /// tfuncLoadRows with xml.c's XmlTable* routines
    #[cfg(feature = "xml")]
    pub fn rows(&self, input: &Row, cx: &ExecCx) -> Result<Vec<Row>> {
        use xml::xpath::{self as xp, XNode};
        let mut out = Vec::new();
        let Some(doc) = self.doc.eval(input, cx, None)? else {
            return Ok(out);
        };
        let io = &cx.io;
        // XmlTableSetDocument: the value as xml_out writes it
        let s = xml::out(&String::from_utf8_lossy(doc.as_bytes()));
        let d = super::xmlfuncs::warn(io, |w| xp::parse_document(&s, w))?;
        let mut ns = Vec::new();
        for (name, e) in &self.ns {
            let Some(uri) = e.eval(input, cx, None)? else {
                return Err(error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "namespace URI must not be null"
                ));
            };
            let Some(name) = name else {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "DEFAULT namespace is not supported"
                ));
            };
            ns.push((name.clone(), text(&Some(uri))));
        }
        let Some(row) = self.row.eval(input, cx, None)? else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "row filter expression must not be null"
            ));
        };
        let row = text(&Some(row));
        if row.is_empty() {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_XQUERY,
                "row path filter must not be empty string"
            ));
        }
        let rowpath = xp::compile(&row)?;
        let mut paths = Vec::with_capacity(self.cols.len());
        for (i, col) in self.cols.iter().enumerate() {
            if i as i32 == self.ordinalitycol {
                paths.push(None);
                continue;
            }
            let filter = match &col.path {
                Some(e) => match e.eval(input, cx, None)? {
                    Some(v) => text(&Some(v)),
                    None => {
                        return Err(error!(
                            sqlstate::NULL_VALUE_NOT_ALLOWED,
                            "column filter expression must not be null"
                        )
                        .detail(
                            "Filter for column \"%s\" is null.",
                            errors::args![&col.name],
                        ));
                    }
                },
                None => col.name.clone(),
            };
            if filter.is_empty() {
                return Err(error!(
                    sqlstate::INVALID_ARGUMENT_FOR_XQUERY,
                    "column path filter must not be empty string"
                ));
            }
            paths.push(Some(xp::compile(&filter)?));
        }
        // XmlTableFetchRow: the row nodes (none unless a node-set)
        let xp::Value::Nodes(nodes) = rowpath.eval(&d, &ns, XNode::Node(0))? else {
            return Ok(out);
        };
        let mut ordinal = 1;
        for node in nodes {
            cx.check_cancel()?;
            let mut r = input.clone();
            for (i, col) in self.cols.iter().enumerate() {
                let Some(path) = &paths[i] else {
                    r.push(Some(Datum::from_i32(ordinal)));
                    ordinal += 1;
                    continue;
                };
                let mut v = value(io, &d, &ns, node, path, col)?;
                if v.is_none()
                    && let Some(def) = &col.def
                {
                    v = def.eval(input, cx, None)?;
                }
                if v.is_none() && col.notnull {
                    return Err(error!(
                        sqlstate::NULL_VALUE_NOT_ALLOWED,
                        "null is not allowed in column \"%s\"",
                        &col.name
                    ));
                }
                r.push(v);
            }
            out.push(r);
        }
        Ok(out)
    }
}

/// matches xml.c XmlTableGetValue
#[cfg(feature = "xml")]
fn value(
    io: &super::typeio::IoCx,
    d: &xml::xpath::XDoc,
    ns: &[(String, String)],
    node: xml::xpath::XNode,
    path: &xml::xpath::XPath,
    col: &XmlCol,
) -> Result<Option<Datum>> {
    use xml::xpath::{Value as V, number_to_string};
    let is_xml = col.typ == types::typoid::XML;
    let s = match path.eval(d, ns, node)? {
        V::Nodes(n) if n.is_empty() => return Ok(None),
        V::Nodes(n) if is_xml => n.iter().map(|&m| d.node_xml(m)).collect(),
        V::Nodes(n) => {
            if n.len() > 1 {
                return Err(error!(
                    sqlstate::CARDINALITY_VIOLATION,
                    "more than one value returned by column XPath expression"
                ));
            }
            d.node_string(n[0])
        }
        V::Str(s) if is_xml => xml::escape_xml(&s),
        V::Str(s) => s,
        // implicit casts from boolean to numbers
        V::Bool(b) if io.cat.typ(col.typ).is_some_and(|t| t.typcategory == b'N') => {
            number_to_string(f64::from(u8::from(b)))
        }
        V::Bool(b) => if b { "true" } else { "false" }.into(),
        V::Num(n) => number_to_string(n),
    };
    super::typeio::input(io, col.typ, &s, col.typmod).map(Some)
}
