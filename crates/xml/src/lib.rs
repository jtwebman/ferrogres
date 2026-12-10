//! The xml type's engine: a libxml2-compatible well-formedness parser, the
//! tree it builds, libxml's serializer, and the SQL/XML helpers of
//! src/backend/utils/adt/xml.c that sit on top of libxml.
//!
//! Errors are built the way xml.c's xml_errorHandler and xml_ereport build
//! them, so the DETAIL text matches a stock server linked with libxml2 2.9.

mod parser;
pub mod tree;
pub mod xmlmap;
pub mod xpath;
pub mod xslt;

use errors::{PgError, Result, args, error, report, sqlstate};
use parser::{DiagKind, Parser};
pub use tree::{Attr, DocType, Document, Element, Kind, Node, NodeId};

/// XMLOPTION / the DOCUMENT|CONTENT argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum XmlOption {
    Document,
    #[default]
    Content,
}

/// A successful parse.
#[derive(Debug)]
pub struct Parsed {
    pub doc: Document,
    /// Parsed as a document (asked for, or CONTENT holding a DOCTYPE).
    pub as_document: bool,
}

/// What parse_xml_decl rejected (the libxml code errdetail_for_xml_code maps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeclError {
    InvalidChar,
    SpaceRequired,
    StandaloneValue,
    VersionMissing,
    MissingEncoding,
    NotFinished,
}

/// An XML declaration as parse_xml_decl reads it.
#[derive(Default, Debug)]
struct Decl {
    /// Bytes the declaration takes (0: none).
    len: usize,
    version: Option<String>,
    encoding: Option<String>,
    /// 1 yes, 0 no, -1 absent.
    standalone: i32,
}

fn is_xml_space(c: u8) -> bool {
    matches!(c, 0x20 | 0x9 | 0xA | 0xD)
}

/// PG_XMLISNAMECHAR / is_valid_xml_namechar.
// ponytail: libxml's XML 1.0 4th-edition tables are approximated by the
// 5th-edition name ranges outside ASCII.
fn pg_name_char(c: u32) -> bool {
    parser::is_name_char(c)
}
fn pg_name_first(c: u32) -> bool {
    parser::is_name_start(c)
}

/// matches src/backend/utils/adt/xml.c parse_xml_decl
fn parse_xml_decl(s: &str) -> std::result::Result<Decl, DeclError> {
    let b = s.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let mut d = Decl {
        standalone: -1,
        ..Decl::default()
    };
    let mut p = 0;
    let skip = |p: &mut usize| {
        while is_xml_space(at(*p)) {
            *p += 1;
        }
    };
    let starts = |p: usize, lit: &str| b.get(p..).is_some_and(|r| r.starts_with(lit.as_bytes()));
    // quoted value at p: (value, position after it)
    let quoted = |p: usize| -> Option<(String, usize)> {
        let q = at(p);
        if q != b'\'' && q != b'"' {
            return None;
        }
        let end = b[p + 1..].iter().position(|&c| c == q)? + p + 1;
        Some((s[p + 1..end].to_string(), end + 1))
    };
    'done: {
        if !starts(0, "<?xml") {
            break 'done;
        }
        if let Some(c) = s[5..].chars().next()
            && pg_name_char(c as u32)
        {
            break 'done;
        }
        p = 5;
        if !is_xml_space(at(p)) {
            return Err(DeclError::SpaceRequired);
        }
        skip(&mut p);
        if !starts(p, "version") {
            return Err(DeclError::VersionMissing);
        }
        p += 7;
        skip(&mut p);
        if at(p) != b'=' {
            return Err(DeclError::VersionMissing);
        }
        p += 1;
        skip(&mut p);
        let (v, np) = quoted(p).ok_or(DeclError::VersionMissing)?;
        d.version = Some(v);
        p = np;

        let save = p;
        skip(&mut p);
        if starts(p, "encoding") {
            if !is_xml_space(at(save)) {
                return Err(DeclError::SpaceRequired);
            }
            p += 8;
            skip(&mut p);
            if at(p) != b'=' {
                return Err(DeclError::MissingEncoding);
            }
            p += 1;
            skip(&mut p);
            let (v, np) = quoted(p).ok_or(DeclError::MissingEncoding)?;
            d.encoding = Some(v);
            p = np;
        } else {
            p = save;
        }

        let save = p;
        skip(&mut p);
        if starts(p, "standalone") {
            if !is_xml_space(at(save)) {
                return Err(DeclError::SpaceRequired);
            }
            p += 10;
            skip(&mut p);
            if at(p) != b'=' {
                return Err(DeclError::StandaloneValue);
            }
            p += 1;
            skip(&mut p);
            if starts(p, "'yes'") || starts(p, "\"yes\"") {
                d.standalone = 1;
                p += 5;
            } else if starts(p, "'no'") || starts(p, "\"no\"") {
                d.standalone = 0;
                p += 4;
            } else {
                return Err(DeclError::StandaloneValue);
            }
        } else {
            p = save;
        }
        skip(&mut p);
        if !starts(p, "?>") {
            return Err(DeclError::NotFinished);
        }
        p += 2;
    }
    if b[..p].iter().any(|&c| c > 127) {
        return Err(DeclError::InvalidChar);
    }
    d.len = p;
    Ok(d)
}

/// matches xml.c errdetail_for_xml_code
fn decl_error(code: DeclError, e: PgError) -> PgError {
    match code {
        DeclError::InvalidChar => e.detail("Invalid character value.", args![]),
        DeclError::SpaceRequired => e.detail("Space required.", args![]),
        DeclError::StandaloneValue => e.detail("standalone accepts only 'yes' or 'no'.", args![]),
        DeclError::VersionMissing => e.detail("Malformed declaration: missing version.", args![]),
        DeclError::MissingEncoding => e.detail("Missing encoding in text declaration.", args![]),
        DeclError::NotFinished => e.detail("Parsing XML declaration: '?>' expected.", args![]),
    }
}

/// matches xml.c print_xml_decl (the encoding is always the database's,
/// UTF-8, so it is never printed)
fn print_xml_decl(out: &mut String, version: Option<&str>, standalone: i32) -> bool {
    if version.is_some_and(|v| v != "1.0") || standalone != -1 {
        out.push_str("<?xml version=\"");
        out.push_str(version.unwrap_or("1.0"));
        out.push('"');
        match standalone {
            1 => out.push_str(" standalone=\"yes\""),
            0 => out.push_str(" standalone=\"no\""),
            _ => {}
        }
        out.push_str("?>");
        true
    } else {
        false
    }
}

/// matches xml.c xml_doctype_in_content
fn doctype_in_content(s: &str) -> bool {
    let b = s.as_bytes();
    let mut p = 0;
    loop {
        while p < b.len() && is_xml_space(b[p]) {
            p += 1;
        }
        if b.get(p) != Some(&b'<') {
            return false;
        }
        p += 1;
        if b.get(p) == Some(&b'!') {
            p += 1;
            if b[p..].starts_with(b"DOCTYPE") {
                return true;
            }
            if !b[p..].starts_with(b"--") {
                return false;
            }
            match s[p + 2..].find("--") {
                Some(i) if b.get(p + 2 + i + 2) == Some(&b'>') => p = p + 2 + i + 3,
                _ => return false,
            }
            continue;
        }
        if b.get(p) != Some(&b'?') {
            return false;
        }
        p += 1;
        match s[p..].find("?>") {
            Some(i) => p += i + 2,
            None => return false,
        }
    }
}

/// Sorts a parser's diagnostics as xml_errorHandler does (strictness
/// WELLFORMED): warnings are raised now, errors gathered into one detail.
/// Returns the detail if the parse failed.
fn collect(p: &Parser, warnings: &mut Vec<PgError>) -> Option<String> {
    let mut buf = String::new();
    let mut occurred = false;
    for d in &p.diags {
        match d.kind {
            DiagKind::NotWellBalanced if occurred => continue,
            DiagKind::UndeclaredEntity | DiagKind::Namespace | DiagKind::NamespaceWarning => {
                continue;
            }
            DiagKind::Warning => warnings.push(report!(Warning, sqlstate::WARNING, "%s", &d.text)),
            DiagKind::Fatal | DiagKind::Error | DiagKind::NotWellBalanced => {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&d.text);
                occurred = true;
            }
        }
    }
    (occurred || !p.well_formed).then_some(buf)
}

fn xml_error(code: errors::SqlState, msg: &'static str, detail: String) -> PgError {
    let e = match msg {
        "invalid XML document" => error!(code, "invalid XML document"),
        _ => error!(code, "invalid XML content"),
    };
    if detail.is_empty() {
        e
    } else {
        e.detail("%s", args![detail])
    }
}

/// matches xml.c xml_parse: checks `data` and builds its tree. An Err is
/// what xml.c reports through errsave; warnings libxml raised along the
/// way are pushed to `warnings` either way.
pub fn parse(
    data: &str,
    opt: XmlOption,
    preserve_whitespace: bool,
    warnings: &mut Vec<PgError>,
) -> Result<Parsed> {
    let mut as_document = opt == XmlOption::Document;
    let mut decl = Decl {
        standalone: -1,
        ..Decl::default()
    };
    if !as_document {
        decl = parse_xml_decl(data).map_err(|c| {
            decl_error(
                c,
                error!(
                    sqlstate::INVALID_XML_CONTENT,
                    "invalid XML content: invalid XML declaration"
                ),
            )
        })?;
        if doctype_in_content(&data[decl.len..]) {
            as_document = true;
        }
    }
    if as_document {
        let mut p = Parser::new(data.as_bytes(), preserve_whitespace, true);
        p.parse_document();
        if let Some(detail) = collect(&p, warnings) {
            return Err(if opt == XmlOption::Document {
                xml_error(
                    sqlstate::INVALID_XML_DOCUMENT,
                    "invalid XML document",
                    detail,
                )
            } else {
                xml_error(sqlstate::INVALID_XML_CONTENT, "invalid XML content", detail)
            });
        }
        let mut doc = p.doc;
        // xmlCtxtReadDoc's "UTF-8" wins over the declared encoding
        doc.encoding = Some("UTF-8".into());
        return Ok(Parsed {
            doc,
            as_document: true,
        });
    }
    let chunk = &data[decl.len..];
    let mut doc = Document::default();
    if !chunk.is_empty() {
        let mut p = Parser::new(chunk.as_bytes(), preserve_whitespace, false);
        p.parse_chunk();
        if let Some(detail) = collect(&p, warnings) {
            return Err(xml_error(
                sqlstate::INVALID_XML_CONTENT,
                "invalid XML content",
                detail,
            ));
        }
        doc = p.doc;
    }
    doc.version = decl.version;
    doc.encoding = Some("UTF-8".into());
    doc.standalone = decl.standalone;
    Ok(Parsed {
        doc,
        as_document: false,
    })
}

/// matches xml.c xml_out_internal: the declaration rewritten (no encoding;
/// none at all if it says nothing beyond the defaults).
pub fn out(data: &str) -> String {
    // ponytail: a stored value whose declaration does not parse is returned
    // as is, without xml.c's WARNING (it cannot be stored by this server).
    let Ok(d) = parse_xml_decl(data) else {
        return data.to_string();
    };
    let mut buf = String::new();
    let mut len = d.len;
    if !print_xml_decl(&mut buf, d.version.as_deref(), d.standalone)
        && data.as_bytes().get(len) == Some(&b'\n')
    {
        len += 1;
    }
    buf.push_str(&data[len..]);
    buf
}

/// matches xml.c xmlcomment
pub fn comment(s: &str) -> Result<String> {
    if s.contains("--") || s.ends_with('-') {
        return Err(error!(sqlstate::INVALID_XML_COMMENT, "invalid XML comment"));
    }
    Ok(format!("<!--{s}-->"))
}

/// matches xml.c xmltext (libxml xmlEncodeSpecialChars)
pub fn text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

/// matches xml.c xmlconcat
pub fn concat<S: AsRef<str>>(args: &[S]) -> String {
    let mut global_standalone = 1;
    let mut global_version: Option<String> = None;
    let mut version_no_value = false;
    let mut buf = String::new();
    for x in args {
        let x = x.as_ref();
        let d = parse_xml_decl(x).unwrap_or(Decl {
            standalone: -1,
            ..Decl::default()
        });
        if d.standalone == 0 && global_standalone == 1 {
            global_standalone = 0;
        }
        if d.standalone < 0 {
            global_standalone = -1;
        }
        match (&d.version, &global_version) {
            (None, _) => version_no_value = true,
            (Some(v), None) => global_version = Some(v.clone()),
            (Some(v), Some(g)) if v != g => version_no_value = true,
            _ => {}
        }
        buf.push_str(&x[d.len..]);
    }
    if !version_no_value || global_standalone >= 0 {
        let mut b2 = String::new();
        let v = if version_no_value {
            None
        } else {
            global_version.as_deref()
        };
        print_xml_decl(&mut b2, v, global_standalone);
        b2.push_str(&buf);
        return b2;
    }
    buf
}

/// matches xml.c xmlpi: Ok(None) is a NULL result.
pub fn pi(target: &str, arg: Option<&str>, arg_is_null: bool) -> Result<Option<String>> {
    if target.eq_ignore_ascii_case("xml") {
        return Err(error!(
            sqlstate::INVALID_XML_PROCESSING_INSTRUCTION,
            "invalid XML processing instruction"
        )
        .detail(
            "XML processing instruction target name cannot be \"%s\".",
            args![target],
        ));
    }
    if arg_is_null {
        return Ok(None);
    }
    let mut buf = format!("<?{target}");
    if let Some(a) = arg {
        if a.contains("?>") {
            return Err(error!(
                sqlstate::INVALID_XML_PROCESSING_INSTRUCTION,
                "invalid XML processing instruction"
            )
            .detail("XML processing instruction cannot contain \"?>\".", args![]));
        }
        buf.push(' ');
        buf.push_str(a.trim_start_matches(' '));
    }
    buf.push_str("?>");
    Ok(Some(buf))
}

/// matches xml.c xmlroot; `standalone` is the grammar's code (0 YES, 1 NO,
/// 2 NO VALUE, 3 omitted).
pub fn root(data: &str, version: Option<&str>, standalone: i32) -> String {
    let d = parse_xml_decl(data).unwrap_or(Decl {
        standalone: -1,
        ..Decl::default()
    });
    let sa = match standalone {
        0 => 1,
        1 => 0,
        2 => -1,
        _ => d.standalone,
    };
    let mut buf = String::new();
    print_xml_decl(&mut buf, version, sa);
    buf.push_str(&data[d.len..]);
    buf
}

/// matches xml.c xmlelement (libxml's xmlTextWriter output): attribute
/// values unescaped (NULL ones skipped), content already escaped.
pub fn element(name: &str, attrs: &[(&str, Option<&str>)], content: &[String]) -> String {
    let mut out = format!("<{name}");
    for (n, v) in attrs {
        if let Some(v) = v {
            out.push(' ');
            out.push_str(n);
            out.push_str("=\"");
            tree::escape_attr(&mut out, v, true);
            out.push('"');
        }
    }
    if content.is_empty() {
        out.push_str("/>");
        return out;
    }
    out.push('>');
    for c in content {
        out.push_str(c);
    }
    out.push_str("</");
    out.push_str(name);
    out.push('>');
    out
}

/// matches xml.c xmltotext_with_options (XMLSERIALIZE).
pub fn serialize(
    data: &str,
    opt: XmlOption,
    indent: bool,
    warnings: &mut Vec<PgError>,
) -> Result<String> {
    if opt != XmlOption::Document && !indent {
        return Ok(data.to_string());
    }
    let Ok(parsed) = parse(data, opt, !indent, warnings) else {
        return Err(error!(sqlstate::NOT_AN_XML_DOCUMENT, "not an XML document"));
    };
    if !indent {
        return Ok(data.to_string());
    }
    let has_decl = parse_xml_decl(data).is_ok_and(|d| d.len > 0);
    let doc = &parsed.doc;
    let mut s = tree::Saver {
        doc,
        out: String::new(),
        format: true,
        level: 0,
        esc: tree::Escape {
            text_entities: true,
            attr_non_ascii: false,
        },
    };
    if parsed.as_document {
        // xmlDocContentDumpOutput
        if has_decl {
            s.esc.text_entities = false;
            s.out.push_str("<?xml version=");
            tree::quoted(&mut s.out, doc.version.as_deref().unwrap_or("1.0"));
            if let Some(e) = &doc.encoding {
                s.out.push_str(" encoding=");
                tree::quoted(&mut s.out, e);
            }
            match doc.standalone {
                0 => s.out.push_str(" standalone=\"no\""),
                1 => s.out.push_str(" standalone=\"yes\""),
                _ => {}
            }
            s.out.push_str("?>\n");
        }
        for &c in &doc.nodes[0].children {
            s.node(c, true);
            s.out.push('\n');
        }
    } else {
        for (i, &c) in doc.nodes[0].children.iter().enumerate() {
            if i > 0 && !matches!(doc.nodes[c].kind, Kind::Text(_)) {
                s.out.push('\n');
            }
            s.node(c, true);
        }
    }
    let mut out = s.out;
    if opt == XmlOption::Document {
        while out.ends_with(['\n', '\r']) {
            out.pop();
        }
    }
    Ok(out)
}

/// matches xml.c xml_is_document
pub fn is_document(data: &str, warnings: &mut Vec<PgError>) -> bool {
    parse(data, XmlOption::Document, true, warnings).is_ok()
}

/// matches xml.c wellformed_xml
pub fn is_well_formed(data: &str, opt: XmlOption, warnings: &mut Vec<PgError>) -> bool {
    parse(data, opt, true, warnings).is_ok()
}

/// matches xml.c map_sql_identifier_to_xml_name
pub fn map_sql_identifier_to_xml_name(
    ident: &str,
    fully_escaped: bool,
    escape_period: bool,
) -> String {
    let mut out = String::new();
    for (i, c) in ident.char_indices() {
        let rest = &ident[i..];
        if c == ':' && (i == 0 || fully_escaped) {
            out.push_str("_x003A_");
        } else if c == '_' && rest.as_bytes().get(1) == Some(&b'x') {
            out.push_str("_x005F_");
        } else if fully_escaped
            && i == 0
            && rest.len() >= 3
            && rest[..3].eq_ignore_ascii_case("xml")
        {
            out.push_str(if c == 'x' { "_x0078_" } else { "_x0058_" });
        } else if escape_period && c == '.' {
            out.push_str("_x002E_");
        } else if !(if i == 0 {
            pg_name_first(c as u32)
        } else {
            pg_name_char(c as u32)
        }) {
            out.push_str(&format!("_x{:04X}_", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// matches xml.c map_xml_name_to_sql_identifier
pub fn map_xml_name_to_sql_identifier(name: &str) -> String {
    let b = name.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_'
            && b.get(i + 1) == Some(&b'x')
            && b.len() >= i + 7
            && b[i + 2..i + 6].iter().all(u8::is_ascii_hexdigit)
            && b[i + 6] == b'_'
        {
            let u = u32::from_str_radix(&name[i + 2..i + 6], 16).unwrap_or(0);
            out.push(char::from_u32(u).unwrap_or('\u{FFFD}'));
            i += 7;
            continue;
        }
        let c = name[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// matches xml.c escape_xml
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#x0d;"),
            c => out.push(c),
        }
    }
    out
}

/// libxml xmlOutputBufferWriteBase64 (xmlbinary = base64).
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut linelen = 0;
    for g in data.chunks(3) {
        let i = [g[0], *g.get(1).unwrap_or(&0), *g.get(2).unwrap_or(&0)];
        if linelen >= 72 {
            out.push_str("\r\n");
            linelen = 0;
        }
        out.push(T[(i[0] >> 2) as usize] as char);
        out.push(T[(((i[0] & 3) << 4) | (i[1] >> 4)) as usize] as char);
        out.push(if g.len() < 2 {
            '='
        } else {
            T[(((i[1] & 0xF) << 2) | (i[2] >> 6)) as usize] as char
        });
        out.push(if g.len() < 3 {
            '='
        } else {
            T[(i[2] & 0x3F) as usize] as char
        });
        linelen += 4;
    }
    out
}

/// libxml xmlOutputBufferWriteBinHex (xmlbinary = hex).
pub fn binhex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02X}")).collect()
}

#[cfg(test)]
mod tests;
