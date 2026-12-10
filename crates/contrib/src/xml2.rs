//! contrib/xml2 (`$libdir/pgxml`): xpath.c's `xml_encode_special_chars`,
//! `xpath_nodeset`/`xpath_list`/`xpath_string`/`xpath_number`/`xpath_bool`
//! and `xpath_table` on [`ext::xml`], and xslt_proc.c's `xslt_process` as
//! stock builds it with libxslt.
//!
//! xml2 parses under `PG_XML_STRICTNESS_LEGACY`: a document that is not
//! well-formed gives NULL (an all-NULL row in `xpath_table`), not an error,
//! and an XPath run-time error a NULL result.

use ext::xml::{Document, Stylesheet, Value, XPath};
use ext::{
    Command, Cx, Datum, Function, Library, Registry, Result, Rows, args, error, report, sqlstate,
};

pub const LIBRARY: Library = Library {
    name: "pgxml",
    register,
};

fn register(r: &mut Registry) {
    r.add(
        "xml_encode_special_chars",
        Function::Strict(xml_encode_special_chars),
    );
    r.add("xpath_nodeset", Function::WithCx(xpath_nodeset));
    r.add("xpath_list", Function::WithCx(xpath_list));
    r.add("xpath_string", Function::WithCx(xpath_string));
    r.add("xpath_number", Function::WithCx(xpath_number));
    r.add("xpath_bool", Function::WithCx(xpath_bool));
    r.add("xpath_table", Function::WithCxSet(xpath_table));
    r.add("xslt_process", Function::Strict(xslt_process));
}

fn text(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
}

/// The text arguments (all strict, so none is NULL).
fn texts(a: &[Option<Datum>]) -> Vec<String> {
    a.iter()
        .map(|d| d.as_ref().map(text).unwrap_or_default())
        .collect()
}

/// `xmlEncodeSpecialChars`: `<`, `>`, `&`, `"` and CR as entities.
fn xml_encode_special_chars(a: &[Datum]) -> Result<Datum> {
    let mut out = String::new();
    for c in text(&a[0]).chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    Ok(Datum::from_bytes(out.as_bytes()))
}

/// `xmlReadMemory`: `None` when not well-formed (legacy strictness).
fn parse(doc: &str) -> Result<Option<Document>> {
    match Document::parse(doc) {
        Ok(d) => Ok(Some(d)),
        Err(e) if e.code == sqlstate::INVALID_XML_DOCUMENT => Ok(None),
        Err(e) => Err(e),
    }
}

/// `xmlXPathCtxtCompile`, failing as xml2 does.
fn compile(path: &str) -> Result<XPath> {
    XPath::compile(path).map_err(|e| {
        let detail = e.detail.map(|m| m.render());
        let err = error!(sqlstate::INVALID_ARGUMENT_FOR_XQUERY, "XPath Syntax Error");
        match detail {
            Some(d) => err.detail("%s", args![d]),
            None => err,
        }
    })
}

/// `pgxml_xpath`: the document and the result of `path` with the root
/// element as context node; `None` when the document is not well-formed or
/// the evaluation fails.
fn pgxml_xpath(doc: &str, path: &str) -> Result<Option<(Document, Value)>> {
    let Some(d) = parse(doc)? else {
        return Ok(None);
    };
    let xp = compile(path)?;
    let ctx = d.root_element().unwrap_or(d.root());
    Ok(d.eval(&xp, ctx).ok().map(|v| (d, v)))
}

/// `elog(NOTICE, "unsupported XQuery result: %d", res->type)`: libxml's
/// `XPATH_BOOLEAN` 2, `XPATH_NUMBER` 3.
fn unsupported(cx: &dyn Cx, v: &Value) -> String {
    let t = if matches!(v, Value::Bool(_)) { 2 } else { 3 };
    cx.notice(report!(
        Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        "unsupported XQuery result: %d",
        t
    ));
    "<unsupported/>".into()
}

/// `pgxml_result_to_text` + `pgxmlNodeSetToText`.
fn result_to_text(
    cx: &dyn Cx,
    d: &Document,
    v: &Value,
    toptag: &str,
    septag: &str,
    plainsep: Option<&str>,
) -> String {
    let n = match v {
        Value::Nodes(n) => n,
        Value::String(s) => return s.clone(),
        _ => return unsupported(cx, v),
    };
    let mut out = String::new();
    if !toptag.is_empty() {
        out.push_str(&format!("<{toptag}>"));
    }
    for (i, &node) in n.iter().enumerate() {
        if let Some(sep) = plainsep {
            out.push_str(&d.string_value(node));
            if i + 1 < n.len() {
                out.push_str(sep);
            }
        } else {
            if !septag.is_empty() {
                out.push_str(&format!("<{septag}>"));
            }
            out.push_str(&d.dump(node));
            if !septag.is_empty() {
                out.push_str(&format!("</{septag}>"));
            }
        }
    }
    if !toptag.is_empty() {
        out.push_str(&format!("</{toptag}>"));
    }
    out
}

fn text_result(s: Option<String>) -> Result<Option<Datum>> {
    Ok(s.map(|s| Datum::from_bytes(s.as_bytes())))
}

fn xpath_nodeset(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let t = texts(a);
    let r = pgxml_xpath(&t[0], &t[1])?;
    text_result(r.map(|(d, v)| result_to_text(cx, &d, &v, &t[2], &t[3], None)))
}

fn xpath_list(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let t = texts(a);
    let r = pgxml_xpath(&t[0], &t[1])?;
    text_result(r.map(|(d, v)| result_to_text(cx, &d, &v, "", "", Some(&t[2]))))
}

fn xpath_string(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let t = texts(a);
    let r = pgxml_xpath(&t[0], &format!("string({})", t[1]))?;
    text_result(r.map(|(d, v)| result_to_text(cx, &d, &v, "", "", None)))
}

fn xpath_number(_: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let t = texts(a);
    let f = pgxml_xpath(&t[0], &t[1])?.map(|(d, v)| d.to_number(&v) as f32);
    Ok(f.filter(|f| !f.is_nan()).map(Datum::from_f32))
}

fn xpath_bool(_: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let t = texts(a);
    let b = pgxml_xpath(&t[0], &t[1])?.is_some_and(|(_, v)| v.to_bool());
    Ok(Some(Datum::from_bool(b)))
}

/// `xpath_table(key, document, relation, xpaths, condition)`: one row per
/// document and node index, the n-th node of each `|`-separated path.
fn xpath_table(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let t = texts(a);
    let desc = cx.result_columns()?;
    if desc.is_empty() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "xpath_table must have at least one output column"
        ));
    }
    // split the paths, stopping once there is one per output column
    let mut paths: Vec<&str> = Vec::new();
    let mut rest = Some(t[3].as_str());
    while paths.len() < desc.len() - 1
        && let Some(r) = rest
    {
        let (p, more) = r.split_once('|').map_or((r, None), |(p, m)| (p, Some(m)));
        paths.push(p);
        rest = more;
    }
    let sql = format!("SELECT {}, {} FROM {} WHERE {}", t[0], t[1], t[2], t[4]);
    let res = cx.query(&sql, &[], false, 0)?;
    if res.command != Command::Select {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "xpath_table: SPI execution failed for query %s", sql
        ));
    }
    if res.columns.len() != 2 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "expression returning multiple columns is not valid in parameter list"
        )
        .detail(
            "Expected two columns in SPI result, got %d.",
            args![res.columns.len()],
        ));
    }
    let mut out = Vec::new();
    for row in 0..res.rows.len() {
        let mut values: Vec<Option<String>> = vec![None; desc.len()];
        values[0] = res.text(cx, row, 0)?;
        let doc = match res.text(cx, row, 1)? {
            Some(s) => parse(&s)?,
            None => None,
        };
        let Some(doc) = doc else {
            // not well-formed: an all-NULL row (but the key)
            out.push(build(cx, &desc, &values)?);
            continue;
        };
        let ctx = doc.root_element().unwrap_or(doc.root());
        for rownr in 0.. {
            let mut had_values = false;
            for (j, p) in paths.iter().enumerate() {
                let Ok(v) = doc.eval(&compile(p)?, ctx) else {
                    values[j + 1] = None;
                    continue;
                };
                values[j + 1] = match &v {
                    Value::Nodes(n) => n.get(rownr).map(|&n| {
                        had_values = true;
                        doc.string_value(n)
                    }),
                    Value::String(s) => Some(s.clone()),
                    _ => Some(unsupported(cx, &v)),
                };
            }
            if !had_values {
                break;
            }
            out.push(build(cx, &desc, &values)?);
        }
    }
    Ok(Box::new(out.into_iter().map(Ok)))
}

/// `BuildTupleFromCStrings`.
fn build(cx: &dyn Cx, desc: &[ext::Column], vals: &[Option<String>]) -> Result<Vec<Option<Datum>>> {
    desc.iter()
        .zip(vals)
        .map(|(c, v)| {
            v.as_ref()
                .map(|s| cx.type_input(c.typid, s, c.typmod))
                .transpose()
        })
        .collect()
}

/// xslt_proc.c `parse_params`: `name=value,...`, each value an XPath
/// expression; a name without `=` ends the list.
fn parse_params(s: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let Some((name, after)) = rest.split_once('=') else {
            break;
        };
        let (value, more) = after.split_once(',').unwrap_or((after, ""));
        out.push((name, value));
        rest = more;
    }
    out
}

/// `xslt_process(document, stylesheet [, params])`.
fn xslt_process(a: &[Datum]) -> Result<Datum> {
    let t: Vec<String> = a.iter().map(text).collect();
    // xml_ereport: the parse errors keep libxml's messages as the DETAIL
    let reparse = |e: ext::Error, doc: bool| {
        if e.code != sqlstate::INVALID_XML_DOCUMENT {
            return e;
        }
        let err = if doc {
            error!(sqlstate::INVALID_XML_DOCUMENT, "error parsing XML document")
        } else {
            error!(
                sqlstate::INVALID_XML_DOCUMENT,
                "error parsing stylesheet as XML document"
            )
        };
        match e.detail.map(|m| m.render()) {
            Some(d) => err.detail("%s", args![d]),
            None => err,
        }
    };
    let doc = Document::parse(&t[0]).map_err(|e| reparse(e, true))?;
    let ss = Document::parse(&t[1]).map_err(|e| reparse(e, false))?;
    let params = t.get(2).map_or(Vec::new(), |p| parse_params(p));
    let out = Stylesheet::compile(&ss)?.apply(&doc, &params)?;
    Ok(Datum::from_bytes(out.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_special_chars() {
        let d =
            xml_encode_special_chars(&[Datum::from_bytes(&b"<a href=\"x\">&\r'</a>"[..])]).unwrap();
        assert_eq!(
            d.as_bytes(),
            b"&lt;a href=&quot;x&quot;&gt;&amp;&#13;'&lt;/a&gt;"
        );
    }

    #[test]
    fn params() {
        assert_eq!(
            parse_params("n1=\"v1\",n2='x',bad"),
            [("n1", "\"v1\""), ("n2", "'x'")]
        );
        assert_eq!(parse_params("a=1"), [("a", "1")]);
        assert!(parse_params("").is_empty());
    }
}
