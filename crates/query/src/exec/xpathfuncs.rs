//! xpath(), xpath_exists() and xmlexists() (src/backend/utils/adt/xml.c
//! xpath_internal) on the xml crate's XPath engine. Without the `xml`
//! feature they fail as a server built without libxml does.

#[cfg(feature = "xml")]
use super::funcs::FnCx;
use super::funcs::Native;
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
