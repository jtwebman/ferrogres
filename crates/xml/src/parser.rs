//! A well-formedness parser that reports errors the way libxml2 2.9 does
//! (parser.c): same messages, same positions, same recovery, so the DETAIL
//! lines of "invalid XML content" match a stock server built with libxml.
//! Each function names the libxml function it follows.

use crate::tree::{Attr, DocType, Document, Element, Kind, NodeId};
use std::collections::HashMap;

pub(crate) const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// How xml.c's xml_errorHandler treats a libxml error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiagKind {
    /// Parser domain, XML_ERR_FATAL.
    Fatal,
    /// XML_ERR_NOT_WELL_BALANCED: dropped once another error was logged.
    NotWellBalanced,
    /// Parser domain, XML_ERR_ERROR.
    Error,
    /// XML_WAR_UNDECLARED_ENTITY: always dropped.
    UndeclaredEntity,
    Warning,
    /// Namespace domain: dropped when only checking well-formedness.
    Namespace,
    NamespaceWarning,
}

#[derive(Clone, Debug)]
pub(crate) struct Diag {
    pub kind: DiagKind,
    /// "line N: message" plus libxml's two context lines.
    pub text: String,
}

#[derive(Clone)]
enum EntKind {
    Internal,
    External,
    Unparsed,
}

#[derive(Clone)]
struct Entity {
    kind: EntKind,
    /// Replacement text (character references expanded).
    value: String,
}

enum EntRef {
    Predef(char),
    Internal(String),
    External,
    Other,
}

struct Tag {
    local: String,
    prefix: Option<String>,
    line: usize,
    ns: usize,
    /// The element node was pushed onto `node`.
    pushed: bool,
}

pub(crate) struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
    pub diags: Vec<Diag>,
    pub well_formed: bool,
    disable_sax: bool,
    halted: bool,
    pub doc: Document,
    /// ctxt->node: open nodes, top = where new nodes go.
    node: Vec<NodeId>,
    names: Vec<Tag>,
    space: Vec<i8>,
    ns: Vec<(Option<String>, String)>,
    keep_blanks: bool,
    replace_entities: bool,
    entities: HashMap<String, Entity>,
    has_external_subset: bool,
    has_pe_refs: bool,
    standalone: i32,
    in_subset: bool,
    depth: usize,
    entity_loop: bool,
    /// (position, line) of the last line() answer
    line_cache: std::cell::Cell<(usize, usize)>,
}

fn is_blank(c: u8) -> bool {
    matches!(c, 0x20 | 0x9 | 0xA | 0xD)
}

pub(crate) fn is_char(c: u32) -> bool {
    matches!(c, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
}

fn is_byte_char(c: u8) -> bool {
    c >= 0x20 || matches!(c, 0x9 | 0xA | 0xD)
}

/// xmlIsNameStartChar (XML 1.0 5th edition).
pub(crate) fn is_name_start(c: u32) -> bool {
    matches!(c, 0x61..=0x7A | 0x41..=0x5A | 0x5F | 0x3A
        | 0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0x2FF | 0x370..=0x37D
        | 0x37F..=0x1FFF | 0x200C..=0x200D | 0x2070..=0x218F
        | 0x2C00..=0x2FEF | 0x3001..=0xD7FF | 0xF900..=0xFDCF
        | 0xFDF0..=0xFFFD | 0x10000..=0xEFFFF)
}

/// xmlIsNameChar.
pub(crate) fn is_name_char(c: u32) -> bool {
    is_name_start(c)
        || matches!(c, 0x30..=0x39 | 0x2D | 0x2E | 0xB7 | 0x300..=0x36F | 0x203F..=0x2040)
}

/// test_char_data: the bytes xmlParseCharData's fast path takes as is.
fn plain_char_data(c: u8) -> bool {
    (c == 0x9 || (0x20..=0x7F).contains(&c)) && !matches!(c, b'<' | b'&' | b']')
}

fn trunc50(s: &str) -> &str {
    let mut n = s.len().min(50);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// xmlParserPrintFileContextInternal (2.9): the input line around `pos`
/// (at most 80 bytes) and a caret line under `pos`.
fn context(s: &[u8], pos: usize) -> String {
    let at = |i: usize| s.get(i).copied().unwrap_or(0);
    let mut cur = pos.min(s.len());
    while cur > 0 && matches!(at(cur), b'\n' | b'\r') {
        cur -= 1;
    }
    let mut n = 0;
    loop {
        let ok = n < 80;
        n += 1;
        if !(ok && cur > 0 && !matches!(at(cur), b'\n' | b'\r')) {
            break;
        }
        cur -= 1;
    }
    if matches!(at(cur), b'\n' | b'\r') {
        cur += 1;
    }
    let col = pos.saturating_sub(cur);
    let mut content = Vec::new();
    while at(cur) != 0 && !matches!(at(cur), b'\n' | b'\r') && content.len() < 80 {
        content.push(at(cur));
        cur += 1;
    }
    let mut caret = Vec::new();
    let mut n = 0;
    loop {
        if n >= col {
            break;
        }
        let ok = n < 79;
        n += 1;
        if !ok || caret.len() >= content.len() {
            break;
        }
        let c = content[caret.len()];
        caret.push(if c == b'\t' { b'\t' } else { b' ' });
    }
    caret.push(b'^');
    format!(
        "{}\n{}\n",
        String::from_utf8_lossy(&content),
        String::from_utf8_lossy(&caret)
    )
}

fn chop(s: &mut String) {
    while s.ends_with('\n') {
        s.pop();
    }
}

/// One error as xml_errorHandler formats it.
pub(crate) fn format_diag(s: &[u8], pos: usize, line: usize, msg: &str) -> String {
    let mut b = format!("line {line}: {msg}");
    chop(&mut b);
    b.push('\n');
    b.push_str(&context(s, pos));
    chop(&mut b);
    b
}

/// A loose RFC 3986 check standing in for xmlParseURI.
fn valid_uri(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'%' {
            if !(i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit()) {
                return false;
            }
            i += 3;
            continue;
        }
        if !(c.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=".contains(&c)) {
            return false;
        }
        i += 1;
    }
    true
}

fn has_scheme(s: &str) -> bool {
    let Some(i) = s.find(':') else { return false };
    let sch = &s.as_bytes()[..i];
    !sch.is_empty()
        && sch[0].is_ascii_alphabetic()
        && sch
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(c))
}

impl<'a> Parser<'a> {
    pub fn new(s: &'a [u8], keep_blanks: bool, replace_entities: bool) -> Self {
        Parser {
            s,
            pos: 0,
            diags: Vec::new(),
            well_formed: true,
            disable_sax: false,
            halted: false,
            doc: Document::default(),
            node: Vec::new(),
            names: Vec::new(),
            space: vec![-1],
            ns: Vec::new(),
            keep_blanks,
            replace_entities,
            entities: HashMap::new(),
            has_external_subset: false,
            has_pe_refs: false,
            standalone: -1,
            in_subset: false,
            depth: 0,
            entity_loop: false,
            line_cache: std::cell::Cell::new((0, 1)),
        }
    }

    // ---- input ----

    fn at(&self, i: usize) -> u8 {
        if self.halted {
            0
        } else {
            self.s.get(i).copied().unwrap_or(0)
        }
    }
    fn c(&self) -> u8 {
        self.at(self.pos)
    }
    fn nxt(&self, k: usize) -> u8 {
        self.at(self.pos + k)
    }
    fn looking_at(&self, lit: &str) -> bool {
        !self.halted && self.s[self.pos.min(self.s.len())..].starts_with(lit.as_bytes())
    }
    /// CUR_CHAR: the character at `i` and its length; CR LF and CR read as LF.
    fn char_at(&self, i: usize) -> (u32, usize) {
        let b = self.at(i);
        if b < 0x80 {
            if b == 0xD {
                return (0xA, if self.at(i + 1) == 0xA { 2 } else { 1 });
            }
            return (b as u32, 1);
        }
        let len = match b {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            _ => 4,
        };
        let mut c = (b as u32) & (0x7F >> len);
        for k in 1..len {
            c = (c << 6) | (self.at(i + k) as u32 & 0x3F);
        }
        (c, len)
    }
    fn cur_char(&self) -> (u32, usize) {
        self.char_at(self.pos)
    }
    fn skip_blanks(&mut self) -> usize {
        let start = self.pos;
        while is_blank(self.c()) {
            self.pos += 1;
        }
        self.pos - start
    }
    /// The 1-based line of `pos`, counted from the last answer (not from the
    /// start each time, which made many errors or elements quadratic).
    fn line(&self) -> usize {
        let pos = self.pos.min(self.s.len());
        let (from, n) = match self.line_cache.get() {
            (p, n) if p <= pos => (p, n),
            _ => (0, 1),
        };
        let n = n + self.s[from..pos].iter().filter(|&&b| b == b'\n').count();
        self.line_cache.set((pos, n));
        n
    }
    fn halt(&mut self) {
        self.halted = true;
        self.disable_sax = true;
    }

    // ---- errors ----

    fn report(&mut self, kind: DiagKind, msg: &str) -> bool {
        if self.disable_sax && self.halted {
            return false;
        }
        let text = format_diag(self.s, self.pos, self.line(), msg);
        self.diags.push(Diag { kind, text });
        true
    }
    /// xmlFatalErr / xmlFatalErrMsg*.
    fn fatal(&mut self, msg: &str) {
        if self.report(DiagKind::Fatal, msg) {
            self.well_formed = false;
            self.disable_sax = true;
        }
    }
    fn fatal_kind(&mut self, kind: DiagKind, msg: &str) {
        if self.report(kind, msg) {
            self.well_formed = false;
            self.disable_sax = true;
        }
    }
    fn warning(&mut self, msg: &str) {
        self.report(DiagKind::Warning, msg);
    }
    fn ns_err(&mut self, msg: &str) {
        self.report(DiagKind::Namespace, msg);
    }
    /// xmlErrAttributeDup.
    fn attr_dup(&mut self, prefix: Option<&str>, name: &str) {
        match prefix {
            None => self.fatal(&format!("Attribute {name} redefined\n")),
            Some(p) => self.fatal(&format!("Attribute {p}:{name} redefined\n")),
        }
    }

    // ---- tree (SAX2) ----

    fn parent(&self) -> NodeId {
        self.node.last().copied().unwrap_or(0)
    }
    fn add(&mut self, kind: Kind) -> Option<NodeId> {
        if self.disable_sax {
            return None;
        }
        let p = self.parent();
        Some(self.doc.add(p, kind))
    }
    fn characters(&mut self, s: &str) {
        if !self.disable_sax {
            let p = self.parent();
            self.doc.add_text(p, s);
        }
    }

    // ---- names ----

    fn parse_name_with(&mut self, start: fn(u32) -> bool, more: fn(u32) -> bool) -> Option<String> {
        let (c, l) = self.cur_char();
        if !start(c) {
            return None;
        }
        let b = self.pos;
        self.pos += l;
        loop {
            let (c, l) = self.cur_char();
            if !more(c) {
                break;
            }
            self.pos += l;
        }
        Some(String::from_utf8_lossy(&self.s[b..self.pos]).into_owned())
    }
    /// xmlParseName.
    fn parse_name(&mut self) -> Option<String> {
        self.parse_name_with(is_name_start, is_name_char)
    }
    /// xmlParseNCName.
    fn parse_ncname(&mut self) -> Option<String> {
        self.parse_name_with(
            |c| c != 0x3A && is_name_start(c),
            |c| c != 0x3A && is_name_char(c),
        )
    }
    /// xmlParseNmtoken.
    fn parse_nmtoken(&mut self) -> Option<String> {
        self.parse_name_with(is_name_char, is_name_char)
    }

    /// xmlParseQName: (local name, prefix).
    fn parse_qname(&mut self) -> Option<(String, Option<String>)> {
        let Some(l) = self.parse_ncname() else {
            if self.c() == b':'
                && let Some(l) = self.parse_name()
            {
                self.ns_err(&format!("Failed to parse QName '{l}'\n"));
                return Some((l, None));
            }
            return None;
        };
        if self.c() != b':' {
            return Some((l, None));
        }
        self.pos += 1;
        let p = l;
        let Some(l) = self.parse_ncname() else {
            if self.halted {
                return None;
            }
            self.ns_err(&format!("Failed to parse QName '{p}:'\n"));
            let tmp = self.parse_nmtoken().unwrap_or_default();
            return Some((format!("{p}:{tmp}"), None));
        };
        if self.c() == b':' {
            self.ns_err(&format!("Failed to parse QName '{p}:{l}:'\n"));
            self.pos += 1;
            let tmp = self.parse_name().unwrap_or_default();
            return Some((format!("{l}:{tmp}"), Some(p)));
        }
        Some((l, Some(p)))
    }

    /// xmlGetNamespace.
    fn get_namespace(&self, prefix: Option<&str>) -> Option<String> {
        if prefix == Some("xml") {
            return Some(XML_NS.to_string());
        }
        let (_, uri) = self.ns.iter().rev().find(|(p, _)| p.as_deref() == prefix)?;
        if prefix.is_none() && uri.is_empty() {
            return None;
        }
        Some(uri.clone())
    }

    // ---- references ----

    /// xmlParseCharRef: the character, or 0 after an error.
    fn parse_char_ref(&mut self) -> u32 {
        let mut val: u32 = 0;
        if self.c() == b'&' && self.nxt(1) == b'#' && self.nxt(2) == b'x' {
            self.pos += 3;
            while self.c() != b';' {
                let d = match self.c() {
                    c @ b'0'..=b'9' => c - b'0',
                    c @ b'a'..=b'f' => c - b'a' + 10,
                    c @ b'A'..=b'F' => c - b'A' + 10,
                    _ => {
                        self.fatal("CharRef: invalid hexadecimal value\n");
                        val = 0;
                        break;
                    }
                };
                val = (val * 16 + d as u32).min(0x110000);
                self.pos += 1;
            }
            if self.c() == b';' {
                self.pos += 1;
            }
        } else if self.c() == b'&' && self.nxt(1) == b'#' {
            self.pos += 2;
            while self.c() != b';' {
                match self.c() {
                    c @ b'0'..=b'9' => val = (val * 10 + (c - b'0') as u32).min(0x110000),
                    _ => {
                        self.fatal("CharRef: invalid decimal value\n");
                        val = 0;
                        break;
                    }
                }
                self.pos += 1;
            }
            if self.c() == b';' {
                self.pos += 1;
            }
        } else {
            self.fatal("CharRef: invalid value\n");
        }
        if val >= 0x110000 {
            self.fatal("xmlParseCharRef: character reference out of bounds\n");
        } else if is_char(val) {
            return val;
        } else {
            self.fatal(&format!("xmlParseCharRef: invalid xmlChar value {val}\n"));
        }
        0
    }

    /// xmlParseEntityRef.
    fn parse_entity_ref(&mut self, in_attr: bool) -> Option<EntRef> {
        if self.c() != b'&' {
            return None;
        }
        self.pos += 1;
        let Some(name) = self.parse_name() else {
            self.fatal("xmlParseEntityRef: no name\n");
            return None;
        };
        if self.c() != b';' {
            self.fatal("EntityRef: expecting ';'\n");
            return None;
        }
        self.pos += 1;
        let predef = match name.as_str() {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "apos" => Some('\''),
            "quot" => Some('"'),
            _ => None,
        };
        if let Some(c) = predef {
            return Some(EntRef::Predef(c));
        }
        let Some(ent) = self.entities.get(&name).cloned() else {
            if self.standalone == 1 || (!self.has_external_subset && !self.has_pe_refs) {
                self.fatal(&format!("Entity '{name}' not defined\n"));
            } else {
                self.report(
                    DiagKind::UndeclaredEntity,
                    &format!("Entity '{name}' not defined\n"),
                );
                if !self.in_subset && !in_attr {
                    self.add(Kind::EntityRef(name));
                }
            }
            return None;
        };
        match ent.kind {
            EntKind::Unparsed => {
                self.fatal(&format!("Entity reference to unparsed entity {name}\n"));
                Some(EntRef::Other)
            }
            EntKind::External if in_attr => {
                self.fatal(&format!("Attribute references external entity '{name}'\n"));
                Some(EntRef::Other)
            }
            EntKind::External => Some(EntRef::External),
            EntKind::Internal => {
                if in_attr && ent.value.contains('<') {
                    self.fatal(&format!(
                        "'<' in entity '{name}' is not allowed in attributes values\n"
                    ));
                }
                Some(EntRef::Internal(name))
            }
        }
    }

    /// xmlStringDecodeEntities for an attribute value: expands references,
    /// whitespace to spaces.
    fn decode_attr_entity(&mut self, name: &str, out: &mut String, depth: usize) {
        if self.halted {
            return;
        }
        if depth > 40 {
            // halts, so the levels above stop too (they used to go on with
            // their next references: exponential in the fan-out)
            return self.entity_loop();
        }
        let Some(Entity { value, .. }) = self.entities.get(name).cloned() else {
            return;
        };
        let mut it = value.char_indices().peekable();
        while let Some((i, ch)) = it.next() {
            if ch == '&' {
                let rest = &value[i + 1..];
                if let Some(end) = rest.find(';') {
                    let r = &rest[..end];
                    let rep = match r {
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "amp" => Some('&'),
                        "apos" => Some('\''),
                        "quot" => Some('"'),
                        _ => None,
                    };
                    if let Some(c) = rep {
                        out.push(c);
                    } else if self.entities.contains_key(r) {
                        let r = r.to_string();
                        self.decode_attr_entity(&r, out, depth + 1);
                    }
                    for _ in 0..r.chars().count() + 1 {
                        it.next();
                    }
                    continue;
                }
            }
            out.push(if matches!(ch, '\t' | '\n' | '\r') {
                ' '
            } else {
                ch
            });
        }
    }

    /// xmlParseReference.
    fn parse_reference(&mut self) {
        if self.c() != b'&' {
            return;
        }
        if self.nxt(1) == b'#' {
            let v = self.parse_char_ref();
            if v != 0 {
                let mut b = [0; 4];
                self.characters(char::from_u32(v).unwrap_or('\u{FFFD}').encode_utf8(&mut b));
            }
            return;
        }
        let Some(r) = self.parse_entity_ref(false) else {
            return;
        };
        if !self.well_formed {
            return;
        }
        match r {
            EntRef::Predef(c) => {
                let mut b = [0; 4];
                self.characters(c.encode_utf8(&mut b));
            }
            EntRef::Internal(name) if self.replace_entities => self.expand_entity(&name),
            EntRef::Internal(name) => {
                self.add(Kind::EntityRef(name));
            }
            // xmlPgEntityLoader: external entities load as empty
            EntRef::External | EntRef::Other => {}
        }
    }

    /// XML_ERR_ENTITY_LOOP: reported at every level on the way out.
    fn entity_loop(&mut self) {
        self.fatal("Detected an entity reference loop\n");
        self.entity_loop = true;
        self.halt();
    }

    /// The replacement text of an internal entity parsed as content
    /// (xmlParseBalancedChunkMemoryInternal) and added here.
    fn expand_entity(&mut self, name: &str) {
        // xmlParseReference counts one level, the chunk's own context another
        if self.depth + 1 > 40 {
            return self.entity_loop();
        }
        let value = self.entities[name].value.clone();
        let mut sub = Parser::new(value.as_bytes(), self.keep_blanks, self.replace_entities);
        sub.entities = self.entities.clone();
        sub.has_external_subset = self.has_external_subset;
        sub.has_pe_refs = self.has_pe_refs;
        sub.depth = self.depth + 2;
        sub.parse_content();
        if sub.c() == b'<' && sub.nxt(1) == b'/' {
            sub.fatal_kind(DiagKind::NotWellBalanced, "chunk is not well balanced\n");
        } else if sub.c() != 0 {
            sub.fatal("extra content at the end of well balanced chunk\n");
        }
        self.diags.append(&mut sub.diags);
        if sub.entity_loop {
            return self.entity_loop();
        }
        if !sub.well_formed {
            self.fatal(&format!("Entity '{name}' failed to parse\n"));
            return;
        }
        if !self.disable_sax {
            let p = self.parent();
            for &c in &sub.doc.nodes[0].children {
                self.doc.graft(p, &sub.doc, c);
            }
        }
    }

    // ---- character data ----

    /// areBlanks (keepBlanks off): whether blank text between tags is dropped.
    fn are_blanks(&self, text: &[u8], known_blank: bool) -> bool {
        if self.keep_blanks {
            return false;
        }
        let sp = *self.space.last().unwrap_or(&-1);
        if sp == 1 || sp == -2 {
            return false;
        }
        if !known_blank && !text.iter().all(|&b| is_blank(b)) {
            return false;
        }
        if self.node.is_empty() && self.names.is_empty() {
            // ctxt->node == NULL outside any element of a document
            return false;
        }
        let raw = self.c();
        if raw != b'<' && raw != 0xD {
            return false;
        }
        let cur = &self.doc.nodes[self.parent()];
        if cur.children.is_empty() && raw == b'<' && self.nxt(1) == b'/' {
            return false;
        }
        if let Some(&last) = cur.children.last() {
            let is_text = |id: NodeId| matches!(self.doc.nodes[id].kind, Kind::Text(_));
            if is_text(last) || is_text(cur.children[0]) {
                return false;
            }
        }
        true
    }

    fn emit_text(&mut self, start: usize, end: usize, check_blank: bool, known_blank: bool) {
        let text = &self.s[start..end];
        let text_s = String::from_utf8_lossy(text)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if !self.keep_blanks && check_blank {
            if self.are_blanks(text, known_blank) {
                return;
            }
            self.characters(&text_s);
            if let Some(sp) = self.space.last_mut()
                && *sp == -1
            {
                *sp = -2;
            }
        } else {
            self.characters(&text_s);
        }
    }

    /// xmlParseCharData (not in CDATA).
    fn parse_char_data(&mut self) {
        let mut cur = self.pos;
        let mut i = cur;
        loop {
            while matches!(self.at(i), b' ' | b'\n') {
                i += 1;
            }
            if self.at(i) == b'<' {
                self.pos = i;
                if i > cur {
                    self.emit_text(cur, i, true, true);
                }
                return;
            }
            loop {
                while plain_char_data(self.at(i)) || self.at(i) == b'\n' {
                    i += 1;
                }
                if self.at(i) == b']' {
                    if self.at(i + 1) == b']' && self.at(i + 2) == b'>' {
                        self.pos = cur;
                        self.fatal("Sequence ']]>' not allowed in content\n");
                        self.pos = i + 1;
                        return;
                    }
                    i += 1;
                    continue;
                }
                break;
            }
            if i > cur {
                self.pos = i;
                let blank = is_blank(self.at(cur));
                self.emit_text(cur, i, blank, false);
            }
            cur = i;
            self.pos = i;
            if self.at(i) == 0xD && self.at(i + 1) == b'\n' {
                cur = i + 1;
                self.pos = cur;
                i += 2;
                continue;
            }
            let b = self.at(i);
            if b == b'<' || b == b'&' {
                return;
            }
            if !((0x20..=0x7F).contains(&b) || b == 0x9 || b == 0xA) {
                break;
            }
        }
        self.parse_char_data_complex();
    }

    /// xmlParseCharDataComplex.
    fn parse_char_data_complex(&mut self) {
        let start = self.pos;
        loop {
            let (c, l) = self.cur_char();
            if c == b'<' as u32 || c == b'&' as u32 || !is_char(c) {
                break;
            }
            if c == b']' as u32 && self.nxt(1) == b']' && self.nxt(2) == b'>' {
                self.fatal("Sequence ']]>' not allowed in content\n");
            }
            self.pos += l;
        }
        if self.pos > start {
            self.emit_text(start, self.pos, true, false);
        }
        let (c, l) = self.cur_char();
        if c != 0 && !is_char(c) {
            self.fatal(&format!("PCDATA invalid Char value {c}\n"));
            self.pos += l;
        }
    }

    // ---- comments, PIs, CDATA ----

    /// xmlParseComment (fast path for ASCII, xmlParseCommentComplex otherwise).
    fn parse_comment(&mut self) {
        if !self.looking_at("<!--") {
            return;
        }
        self.pos += 4;
        let mut buf: Option<String> = None;
        let mut i = self.pos;
        let fast = |c: u8| (c > b'-' && c <= 0x7F) || (0x20..b'-').contains(&c) || c == 0x09;
        let mut top = true;
        loop {
            if top {
                while self.at(i) == b'\n' {
                    i += 1;
                }
            }
            top = true;
            loop {
                while fast(self.at(i)) {
                    i += 1;
                }
                if self.at(i) == b'\n' {
                    while self.at(i) == b'\n' {
                        i += 1;
                    }
                    continue;
                }
                break;
            }
            if i > self.pos {
                let chunk = String::from_utf8_lossy(&self.s[self.pos..i]).into_owned();
                buf.get_or_insert_default().push_str(&chunk);
            }
            self.pos = i;
            if self.at(i) == 0xD && self.at(i + 1) == b'\n' {
                self.pos = i + 1;
                i += 2;
                top = false;
                continue;
            }
            i = self.pos;
            if self.at(i) == b'-' {
                if self.at(i + 1) == b'-' {
                    if self.at(i + 2) == b'>' {
                        self.pos += 3;
                        self.add(Kind::Comment(buf.unwrap_or_default()));
                        return;
                    }
                    match &buf {
                        Some(b) => {
                            let m = format!("Double hyphen within comment: <!--{}\n", trunc50(b));
                            self.fatal(&m)
                        }
                        None => self.fatal("Double hyphen within comment\n"),
                    }
                    if self.halted {
                        return;
                    }
                    i += 1;
                }
                i += 1;
                top = false;
                continue;
            }
            let b = self.at(i);
            if !((0x20..=0x7F).contains(&b) || b == 0x09 || b == 0x0A) {
                break;
            }
        }
        self.parse_comment_complex(buf.unwrap_or_default());
    }

    /// xmlParseCommentComplex.
    fn parse_comment_complex(&mut self, mut buf: String) {
        let (mut q, ql) = self.cur_char();
        if q == 0 {
            return self.fatal("Comment not terminated\n");
        }
        if !is_char(q) {
            return self.fatal(&format!("xmlParseComment: invalid xmlChar value {q}\n"));
        }
        self.pos += ql;
        let (mut r, rl) = self.cur_char();
        if r == 0 {
            return self.fatal("Comment not terminated\n");
        }
        if !is_char(r) {
            return self.fatal(&format!("xmlParseComment: invalid xmlChar value {q}\n"));
        }
        self.pos += rl;
        let (mut cur, mut l) = self.cur_char();
        if cur == 0 {
            return self.fatal("Comment not terminated\n");
        }
        while is_char(cur) && (cur != b'>' as u32 || r != b'-' as u32 || q != b'-' as u32) {
            if q == b'-' as u32 && r == b'-' as u32 {
                self.fatal("Comment must not contain '--' (double-hyphen)\n");
            }
            buf.push(char::from_u32(q).unwrap_or('\u{FFFD}'));
            q = r;
            r = cur;
            self.pos += l;
            (cur, l) = self.cur_char();
        }
        if cur == 0 {
            let m = format!("Comment not terminated \n<!--{}\n", trunc50(&buf));
            self.fatal(&m);
        } else if !is_char(cur) {
            self.fatal(&format!("xmlParseComment: invalid xmlChar value {cur}\n"));
        } else {
            self.pos += 1;
            self.add(Kind::Comment(buf));
        }
    }

    /// xmlParsePITarget.
    fn parse_pi_target(&mut self) -> Option<String> {
        let name = self.parse_name()?;
        let b = name.as_bytes();
        if b.len() >= 3 && b[..3].eq_ignore_ascii_case(b"xml") {
            if name == "xml" {
                self.fatal("XML declaration allowed only at the start of the document\n");
                return Some(name);
            } else if b.len() == 3 {
                self.fatal("Invalid PI name\n");
                return Some(name);
            }
            if name != "xml-stylesheet" && name != "xml-model" {
                self.warning("xmlParsePITarget: invalid name prefix 'xml'\n");
            }
        }
        if name.contains(':') {
            self.ns_err(&format!("colons are forbidden from PI names '{name}'\n"));
        }
        Some(name)
    }

    /// xmlParsePI.
    fn parse_pi(&mut self) {
        if !(self.c() == b'<' && self.nxt(1) == b'?') {
            return;
        }
        self.pos += 2;
        let Some(target) = self.parse_pi_target() else {
            return self.fatal("xmlParsePI : no target name\n");
        };
        if self.c() == b'?' && self.nxt(1) == b'>' {
            self.pos += 2;
            self.add_pi(target, None);
            return;
        }
        if self.skip_blanks() == 0 {
            self.fatal(&format!("ParsePI: PI {target} space expected\n"));
        }
        let start = self.pos;
        loop {
            let (c, l) = self.cur_char();
            if !is_char(c) || (c == b'?' as u32 && self.nxt(1) == b'>') {
                break;
            }
            self.pos += l;
        }
        if self.c() != b'?' {
            self.fatal(&format!("ParsePI: PI {target} never end ...\n"));
        } else {
            let data = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
            self.pos += 2;
            self.add_pi(target, Some(data));
        }
    }

    fn add_pi(&mut self, target: String, data: Option<String>) {
        if self.in_subset {
            if let Some(Kind::DocType(d)) = self.doctype_mut() {
                d.subset.push(match &data {
                    Some(x) => format!("<?{target} {x}?>"),
                    None => format!("<?{target}?>"),
                });
            }
            return;
        }
        self.add(Kind::Pi { target, data });
    }

    /// xmlParseCDSect.
    fn parse_cdsect(&mut self) {
        if !self.looking_at("<![CDATA[") {
            return;
        }
        self.pos += 9;
        let (mut r, rl) = self.cur_char();
        if !is_char(r) {
            return self.fatal("Unregistered error message\n");
        }
        self.pos += rl;
        let (mut s, sl) = self.cur_char();
        if !is_char(s) {
            return self.fatal("Unregistered error message\n");
        }
        self.pos += sl;
        let (mut cur, mut l) = self.cur_char();
        let mut buf = String::new();
        while is_char(cur) && (r != b']' as u32 || s != b']' as u32 || cur != b'>' as u32) {
            buf.push(char::from_u32(r).unwrap_or('\u{FFFD}'));
            r = s;
            s = cur;
            self.pos += l;
            (cur, l) = self.cur_char();
        }
        if cur != b'>' as u32 {
            let m = format!("CData section not finished\n{}\n", trunc50(&buf));
            return self.fatal(&m);
        }
        self.pos += l;
        self.add(Kind::CData(buf));
    }

    // ---- elements ----

    /// xmlParseAttValueComplex.
    fn parse_att_value(&mut self) -> Option<String> {
        let limit = self.c();
        if limit != b'"' && limit != b'\'' {
            self.fatal("AttValue: \" or ' expected\n");
            return None;
        }
        self.pos += 1;
        let mut buf = String::new();
        loop {
            if self.c() == limit {
                break;
            }
            let (c, l) = self.cur_char();
            if !is_char(c) || c == b'<' as u32 || self.halted {
                break;
            }
            if c == b'&' as u32 {
                if self.nxt(1) == b'#' {
                    let v = self.parse_char_ref();
                    if v != 0 {
                        buf.push(char::from_u32(v).unwrap_or('\u{FFFD}'));
                    }
                } else {
                    match self.parse_entity_ref(true) {
                        Some(EntRef::Predef(c)) => buf.push(c),
                        Some(EntRef::Internal(name)) => {
                            if self.replace_entities {
                                self.decode_attr_entity(&name, &mut buf, 0);
                            } else {
                                buf.push('&');
                                buf.push_str(&name);
                                buf.push(';');
                            }
                        }
                        _ => {}
                    }
                }
            } else {
                buf.push(if matches!(c, 0x20 | 0xD | 0xA | 0x9) {
                    ' '
                } else {
                    char::from_u32(c).unwrap_or('\u{FFFD}')
                });
                self.pos += l;
            }
        }
        if self.halted {
            return None;
        }
        if self.c() == b'<' {
            self.fatal("Unescaped '<' not allowed in attributes values\n");
        } else if self.c() != limit {
            let (c, _) = self.cur_char();
            if c != 0 && !is_char(c) {
                self.fatal("invalid character in attribute value\n");
            } else {
                self.fatal("AttValue: ' expected\n");
            }
        } else {
            self.pos += 1;
        }
        Some(buf)
    }

    /// xmlParseAttribute2: (local name, prefix, value) or None if the name
    /// or value is missing.
    fn parse_attribute2(&mut self) -> Option<(String, Option<String>, Option<String>)> {
        let Some((name, prefix)) = self.parse_qname() else {
            self.fatal("error parsing attribute name\n");
            return None;
        };
        self.skip_blanks();
        if self.c() != b'=' {
            self.fatal(&format!(
                "Specification mandates value for attribute {name}\n"
            ));
            return None;
        }
        self.pos += 1;
        self.skip_blanks();
        let val = self.parse_att_value();
        if prefix.as_deref() == Some("xml")
            && name == "space"
            && let Some(v) = &val
        {
            match v.as_str() {
                "default" => *self.space.last_mut().unwrap() = 0,
                "preserve" => *self.space.last_mut().unwrap() = 1,
                _ => self.warning(&format!(
                    "Invalid value \"{v}\" for xml:space : \"default\" or \"preserve\" expected\n"
                )),
            }
        }
        Some((name, prefix, val))
    }

    fn check_ns_uri(&mut self, prefix: Option<&str>, url: &str) {
        let q = match prefix {
            Some(p) => format!("xmlns:{p}: "),
            None => "xmlns: ".to_string(),
        };
        if !valid_uri(url) {
            self.ns_err(&format!("{q}'{url}' is not a valid URI\n"));
        } else if prefix.is_none() && !has_scheme(url) {
            self.report(
                DiagKind::NamespaceWarning,
                &format!("{q}URI {url} is not absolute\n"),
            );
        }
    }

    /// xmlParseStartTag2: the element's (local name, prefix, namespaces
    /// pushed, node pushed).
    fn parse_start_tag2(&mut self) -> Option<(String, Option<String>, usize, bool)> {
        if self.c() != b'<' {
            return None;
        }
        self.pos += 1;
        let Some((local, prefix)) = self.parse_qname() else {
            self.fatal("StartTag: invalid element name\n");
            return None;
        };
        self.skip_blanks();
        let mut atts: Vec<Attr> = Vec::new();
        let mut nsdefs: Vec<(Option<String>, String)> = Vec::new();
        while self.c() != b'>'
            && !(self.c() == b'/' && self.nxt(1) == b'>')
            && is_byte_char(self.c())
            && !self.halted
        {
            let q = self.pos;
            let r = self.parse_attribute2();
            let got_name = r.is_some();
            if let Some((aname, aprefix, Some(v))) = r {
                if aname == "xmlns" && aprefix.is_none() {
                    let mut skip = false;
                    if !v.is_empty() {
                        self.check_ns_uri(None, &v);
                        if v == XML_NS {
                            self.ns_err("xml namespace URI cannot be the default namespace\n");
                            skip = true;
                        } else if v == XMLNS_NS {
                            self.ns_err("reuse of the xmlns namespace name is forbidden\n");
                            skip = true;
                        }
                    }
                    if !skip {
                        if nsdefs.iter().any(|(p, _)| p.is_none()) {
                            self.attr_dup(None, &aname);
                        } else {
                            nsdefs.push((None, v));
                        }
                    }
                } else if aprefix.as_deref() == Some("xmlns") {
                    let msg = if aname == "xml" {
                        (v != XML_NS).then_some("xml namespace prefix mapped to wrong URI\n")
                    } else if v == XML_NS {
                        Some("xml namespace URI mapped to wrong prefix\n")
                    } else if aname == "xmlns" {
                        Some("redefinition of the xmlns prefix is forbidden\n")
                    } else if v == XMLNS_NS {
                        Some("reuse of the xmlns namespace name is forbidden\n")
                    } else {
                        None
                    };
                    if let Some(m) = msg {
                        self.ns_err(m);
                    } else if aname != "xml" {
                        if v.is_empty() {
                            self.ns_err(&format!(
                                "xmlns:{aname}: Empty XML namespace is not allowed\n"
                            ));
                        } else {
                            self.check_ns_uri(Some(&aname), &v);
                            if nsdefs.iter().any(|(p, _)| p.as_deref() == Some(&aname)) {
                                self.attr_dup(Some("xmlns"), &aname);
                            } else {
                                nsdefs.push((Some(aname), v));
                            }
                        }
                    }
                } else {
                    atts.push(Attr {
                        prefix: aprefix,
                        name: aname,
                        value: v,
                    });
                }
            }
            if self.halted {
                break;
            }
            if self.c() == b'>' || (self.c() == b'/' && self.nxt(1) == b'>') {
                break;
            }
            if self.skip_blanks() == 0 {
                self.fatal("attributes construct error\n");
                break;
            }
            if self.pos == q && !got_name {
                self.fatal("internal error: xmlParseStartTag: problem parsing attributes\n");
                break;
            }
        }
        let nb_ns = nsdefs.len();
        self.ns.extend(nsdefs.iter().cloned());
        // the attribute checks
        let mut uris = Vec::with_capacity(atts.len());
        for i in 0..atts.len() {
            let nsname = match &atts[i].prefix {
                Some(p) => {
                    let n = self.get_namespace(Some(p));
                    if n.is_none() {
                        let m = format!(
                            "Namespace prefix {p} for {} on {local} is not defined\n",
                            atts[i].name
                        );
                        self.ns_err(&m);
                    }
                    n
                }
                None => None,
            };
            for j in 0..i {
                if atts[i].name == atts[j].name {
                    if atts[i].prefix == atts[j].prefix {
                        let (p, n) = (atts[i].prefix.clone(), atts[i].name.clone());
                        self.attr_dup(p.as_deref(), &n);
                        break;
                    }
                    if nsname.is_some() && uris[j] == nsname {
                        let m = format!(
                            "Namespaced Attribute {} in '{}' redefined\n",
                            atts[i].name,
                            nsname.as_deref().unwrap_or("")
                        );
                        self.ns_err(&m);
                        break;
                    }
                }
            }
            uris.push(nsname);
        }
        if let Some(p) = &prefix
            && self.get_namespace(Some(p)).is_none()
        {
            let m = format!("Namespace prefix {p} on {local} is not defined\n");
            self.ns_err(&m);
        }
        let pushed = match self.add(Kind::Element(Element {
            prefix: prefix.clone(),
            name: local.clone(),
            ns: nsdefs,
            attrs: atts,
        })) {
            Some(id) => {
                self.node.push(id);
                true
            }
            None => false,
        };
        Some((local, prefix, nb_ns, pushed))
    }

    fn end_element(&mut self, ns: usize, pushed: bool) {
        if pushed {
            self.node.pop();
        }
        let n = self.ns.len().saturating_sub(ns);
        self.ns.truncate(n);
        self.space.pop();
    }

    /// xmlParseElementStart: -1 error, 0 start tag, 1 empty element.
    fn parse_element_start(&mut self) -> i32 {
        if self.names.len() > 256 {
            self.fatal("Excessive depth in document: 256 use XML_PARSE_HUGE option\n");
            self.halt();
            return -1;
        }
        let sp = match self.space.last() {
            None | Some(-2) => -1,
            Some(&v) => v,
        };
        self.space.push(sp);
        let line = self.line();
        let Some((local, prefix, ns, pushed)) = self.parse_start_tag2() else {
            self.space.pop();
            return -1;
        };
        if self.halted {
            return -1;
        }
        if self.c() == b'/' && self.nxt(1) == b'>' {
            self.pos += 2;
            self.end_element(ns, pushed);
            return 1;
        }
        if self.c() == b'>' {
            self.pos += 1;
        } else {
            self.fatal(&format!(
                "Couldn't find end of Start Tag {local} line {line}\n"
            ));
            self.end_element(ns, pushed);
            return -1;
        }
        self.names.push(Tag {
            local,
            prefix,
            line,
            ns,
            pushed,
        });
        0
    }

    /// xmlParseNameAndCompare / xmlParseQNameAndCompare: None on a match,
    /// else the name found ("unparsable" if none).
    fn parse_end_name(&mut self, tag_prefix: Option<&str>, tag_local: &str) -> Option<String> {
        let want = crate::tree::qname(tag_prefix, tag_local);
        let rest = &self.s[self.pos..];
        if rest.starts_with(want.as_bytes()) {
            let after = rest.get(want.len()).copied().unwrap_or(0);
            if after == b'>' || is_blank(after) {
                self.pos += want.len();
                return None;
            }
        }
        if tag_prefix.is_none() {
            let n = self.parse_name();
            if n.as_deref() == Some(tag_local) {
                return None;
            }
            Some(n.unwrap_or_else(|| "unparsable".into()))
        } else {
            match self.parse_qname() {
                Some((l, p)) if l == tag_local && p.as_deref() == tag_prefix => None,
                Some((l, _)) => Some(l),
                None => Some("unparsable".into()),
            }
        }
    }

    /// xmlParseElementEnd / xmlParseEndTag2.
    fn parse_element_end(&mut self) {
        let Some(tag) = self.names.pop() else { return };
        if !(self.c() == b'<' && self.nxt(1) == b'/') {
            self.fatal("EndTag: '</' not found\n");
            return;
        }
        self.pos += 2;
        let mismatch = self.parse_end_name(tag.prefix.as_deref(), &tag.local);
        if self.halted {
            return;
        }
        self.skip_blanks();
        if self.c() != b'>' {
            self.fatal("expected '>'\n");
        } else {
            self.pos += 1;
        }
        if let Some(name) = mismatch {
            let m = format!(
                "Opening and ending tag mismatch: {} line {} and {name}\n",
                tag.local, tag.line
            );
            self.fatal(&m);
        }
        self.end_element(tag.ns, tag.pushed);
    }

    /// xmlParseContentInternal.
    fn parse_content_internal(&mut self) {
        let base = self.names.len();
        while self.c() != 0 && !self.halted {
            let test = self.pos;
            if self.c() == b'<' && self.nxt(1) == b'?' {
                self.parse_pi();
            } else if self.looking_at("<![CDATA[") {
                self.parse_cdsect();
            } else if self.looking_at("<!--") {
                self.parse_comment();
            } else if self.c() == b'<' {
                if self.nxt(1) == b'/' {
                    if self.names.len() <= base {
                        break;
                    }
                    self.parse_element_end();
                } else {
                    self.parse_element_start();
                }
            } else if self.c() == b'&' {
                self.parse_reference();
            } else {
                self.parse_char_data();
            }
            if self.pos == test && !self.halted {
                self.fatal("internal error: detected an error in element content\n");
                self.halt();
                break;
            }
        }
    }

    fn premature_end(&mut self) {
        if let Some(t) = self.names.last() {
            let m = format!("Premature end of data in tag {} line {}\n", t.local, t.line);
            self.fatal(&m);
        }
    }

    /// xmlParseContent.
    pub fn parse_content(&mut self) {
        let base = self.names.len();
        self.parse_content_internal();
        if !self.halted && self.names.len() > base {
            self.premature_end();
        }
    }

    /// xmlParseBalancedChunkMemory on the whole input.
    pub fn parse_chunk(&mut self) {
        self.parse_content();
        if self.c() == b'<' && self.nxt(1) == b'/' {
            self.fatal_kind(DiagKind::NotWellBalanced, "chunk is not well balanced\n");
        } else if self.c() != 0 {
            self.fatal("extra content at the end of well balanced chunk\n");
        }
    }

    /// xmlParseElement.
    fn parse_element(&mut self) {
        if self.parse_element_start() != 0 {
            return;
        }
        self.parse_content_internal();
        if self.halted {
            return;
        }
        if self.c() == 0 {
            return self.premature_end();
        }
        self.parse_element_end();
    }

    // ---- prolog and DTD ----

    /// xmlParseMisc.
    fn parse_misc(&mut self) {
        while !self.halted {
            self.skip_blanks();
            if self.c() == b'<' && self.nxt(1) == b'?' {
                self.parse_pi();
            } else if self.looking_at("<!--") {
                self.parse_comment();
            } else {
                break;
            }
        }
    }

    /// The quoted value after `name` = in the XML declaration
    /// (xmlParseVersionInfo / xmlParseEncodingDecl / xmlParseSDDecl).
    fn decl_value(&mut self, name: &str) -> Option<Option<String>> {
        if !self.looking_at(name) {
            return None;
        }
        self.pos += name.len();
        self.skip_blanks();
        if self.c() != b'=' {
            self.fatal("expected '='\n");
            return Some(None);
        }
        self.pos += 1;
        self.skip_blanks();
        let q = self.c();
        if q != b'"' && q != b'\'' {
            self.fatal("String not started expecting ' or \"\n");
            return Some(None);
        }
        self.pos += 1;
        let v = match name {
            "version" => {
                let b = self.pos;
                if self.c().is_ascii_digit() && self.nxt(1) == b'.' {
                    self.pos += 2;
                    while self.c().is_ascii_digit() {
                        self.pos += 1;
                    }
                    Some(String::from_utf8_lossy(&self.s[b..self.pos]).into_owned())
                } else {
                    if self.c().is_ascii_digit() {
                        self.pos += 1;
                    }
                    None
                }
            }
            "encoding" => {
                let b = self.pos;
                if self.c().is_ascii_alphabetic() {
                    while self.c().is_ascii_alphanumeric() || b"._-".contains(&self.c()) {
                        self.pos += 1;
                    }
                    Some(String::from_utf8_lossy(&self.s[b..self.pos]).into_owned())
                } else {
                    self.fatal("Invalid XML encoding name\n");
                    None
                }
            }
            _ => {
                if self.c() == b'n' && self.nxt(1) == b'o' {
                    self.pos += 2;
                    Some("no".into())
                } else if self.looking_at("yes") {
                    self.pos += 3;
                    Some("yes".into())
                } else {
                    self.fatal("standalone accepts only 'yes' or 'no'\n");
                    None
                }
            }
        };
        if self.c() != q {
            self.fatal("String not closed expecting \" or '\n");
            if name == "encoding" {
                return Some(None);
            }
        } else {
            self.pos += 1;
        }
        Some(v)
    }

    /// xmlParseXMLDecl.
    fn parse_xml_decl(&mut self) {
        self.pos += 5;
        self.doc.standalone = -2;
        if !is_blank(self.c()) {
            self.fatal("Blank needed after '<?xml'\n");
        }
        self.skip_blanks();
        match self.decl_value("version").flatten() {
            None => self.fatal("Malformed declaration expecting version\n"),
            Some(v) => {
                if v != "1.0" {
                    let m = format!("Unsupported version '{v}'\n");
                    if v.starts_with("1.") {
                        self.warning(&m);
                    } else {
                        self.fatal(&m);
                    }
                }
                self.doc.version = Some(v);
            }
        }
        if !is_blank(self.c()) {
            if self.c() == b'?' && self.nxt(1) == b'>' {
                self.pos += 2;
                return;
            }
            self.fatal("Blank needed here\n");
        }
        self.skip_blanks();
        let enc = self.decl_value("encoding").flatten();
        if enc.is_some() && !is_blank(self.c()) {
            if self.c() == b'?' && self.nxt(1) == b'>' {
                self.doc.encoding = enc;
                self.pos += 2;
                return;
            }
            self.fatal("Blank needed here\n");
        }
        self.doc.encoding = enc;
        self.skip_blanks();
        if let Some(v) = self.decl_value("standalone") {
            self.doc.standalone = match v.as_deref() {
                Some("yes") => 1,
                Some("no") => 0,
                _ => -2,
            };
        }
        self.skip_blanks();
        if self.c() == b'?' && self.nxt(1) == b'>' {
            self.pos += 2;
        } else if self.c() == b'>' {
            self.fatal("parsing XML declaration: '?>' expected\n");
            self.pos += 1;
        } else {
            self.fatal("parsing XML declaration: '?>' expected\n");
            while self.c() != 0 && self.c() != b'>' {
                self.pos += 1;
            }
            if self.c() != 0 {
                self.pos += 1;
            }
        }
    }

    /// xmlParseSystemLiteral / xmlParsePubidLiteral.
    fn parse_literal(&mut self, pubid: bool) -> Option<String> {
        let q = self.c();
        if q != b'"' && q != b'\'' {
            self.fatal("SystemLiteral \" or ' expected\n");
            return None;
        }
        self.pos += 1;
        let b = self.pos;
        loop {
            let (c, l) = self.cur_char();
            let ok = if pubid {
                c < 0x80
                    && (c == 0x20
                        || c == 0xD
                        || c == 0xA
                        || (c as u8).is_ascii_alphanumeric()
                        || b"-'()+,./:=?;!*#@$_%".contains(&(c as u8)))
            } else {
                is_char(c)
            };
            if !ok || c == q as u32 {
                break;
            }
            self.pos += l;
        }
        let v = String::from_utf8_lossy(&self.s[b..self.pos]).into_owned();
        if self.c() != q {
            self.fatal("Unfinished System or Public ID \" or ' expected\n");
        } else {
            self.pos += 1;
        }
        Some(v)
    }

    /// xmlParseExternalID (strict): (system id, public id).
    fn parse_external_id(&mut self) -> (Option<String>, Option<String>) {
        if self.looking_at("SYSTEM") {
            self.pos += 6;
            if self.skip_blanks() == 0 {
                self.fatal("Space required after 'SYSTEM'\n");
            }
            let uri = self.parse_literal(false);
            if uri.is_none() {
                self.fatal("SYSTEM or PUBLIC, the URI is missing\n");
            }
            (uri, None)
        } else if self.looking_at("PUBLIC") {
            self.pos += 6;
            if self.skip_blanks() == 0 {
                self.fatal("Space required after 'PUBLIC'\n");
            }
            let pubid = self.parse_literal(true);
            if pubid.is_none() {
                self.fatal("PUBLIC, the Public Identifier is missing\n");
            }
            if self.skip_blanks() == 0 {
                self.fatal("Space required after the Public Identifier\n");
            }
            let uri = self.parse_literal(false);
            if uri.is_none() {
                self.fatal("SYSTEM or PUBLIC, the URI is missing\n");
            }
            (uri, pubid)
        } else {
            (None, None)
        }
    }

    fn doctype_mut(&mut self) -> Option<&mut Kind> {
        let id = (self.doc.nodes[0].children.iter())
            .copied()
            .find(|&c| matches!(self.doc.nodes[c].kind, Kind::DocType(_)))?;
        Some(&mut self.doc.nodes[id].kind)
    }

    /// xmlParseDocTypeDecl.
    fn parse_doctype_decl(&mut self) {
        self.pos += 9;
        self.skip_blanks();
        let name = self.parse_name();
        if name.is_none() {
            self.fatal("xmlParseDocTypeDecl : no DOCTYPE name !\n");
        }
        self.skip_blanks();
        let (uri, pubid) = self.parse_external_id();
        if uri.is_some() || pubid.is_some() {
            self.has_external_subset = true;
        }
        self.skip_blanks();
        self.add(Kind::DocType(DocType {
            name: name.unwrap_or_default(),
            public_id: pubid,
            system_id: uri,
            subset: Vec::new(),
        }));
        if self.c() == b'[' {
            return;
        }
        if self.c() != b'>' {
            self.fatal("DOCTYPE improperly terminated\n");
        }
        self.pos += 1;
    }

    /// xmlParseEntityValue: (replacement text, literal text).
    fn parse_entity_value(&mut self) -> Option<(String, String)> {
        let q = self.c();
        if q != b'"' && q != b'\'' {
            self.fatal("EntityValue: \" or ' expected\n");
            return None;
        }
        self.pos += 1;
        let b = self.pos;
        loop {
            let (c, l) = self.cur_char();
            if !is_char(c) || c == q as u32 {
                break;
            }
            self.pos += l;
        }
        if self.c() != q {
            self.fatal("EntityValue: \" or ' expected\n");
            return None;
        }
        let orig = String::from_utf8_lossy(&self.s[b..self.pos]).into_owned();
        self.pos += 1;
        // '&' and '%' only in references; then character references expand
        let ob = orig.as_bytes();
        let mut i = 0;
        let mut val = String::new();
        while i < ob.len() {
            let c = ob[i];
            if c == b'%' || (c == b'&' && ob.get(i + 1) != Some(&b'#')) {
                let mut sub = Parser::new(&ob[i + 1..], true, false);
                let ok = sub.parse_name().is_some();
                let end = i + 1 + sub.pos;
                if !ok || ob.get(end) != Some(&b';') {
                    let m = format!(
                        "EntityValue: '{}' forbidden except for entities references\n",
                        c as char
                    );
                    self.fatal(&m);
                    return None;
                }
                if c == b'%' {
                    self.fatal("PEReferences forbidden in internal subset\n");
                    return None;
                }
                val.push_str(&orig[i..=end]);
                i = end + 1;
                continue;
            }
            if c == b'&' {
                let mut sub = Parser::new(&ob[i..], true, false);
                let v = sub.parse_char_ref();
                if v != 0 {
                    val.push(char::from_u32(v).unwrap_or('\u{FFFD}'));
                }
                i += sub.pos.max(1);
                continue;
            }
            let ch = orig[i..].chars().next().unwrap();
            val.push(ch);
            i += ch.len_utf8();
        }
        Some((val, orig))
    }

    /// xmlParseEntityDecl.
    fn parse_entity_decl(&mut self) {
        self.pos += 8;
        if self.skip_blanks() == 0 {
            self.fatal("Space required after '<!ENTITY'\n");
        }
        let mut pe = false;
        if self.c() == b'%' {
            self.pos += 1;
            if self.skip_blanks() == 0 {
                self.fatal("Space required after '%'\n");
            }
            pe = true;
        }
        let Some(name) = self.parse_name() else {
            return self.fatal("xmlParseEntityDecl: no name\n");
        };
        if name.contains(':') {
            self.ns_err(&format!(
                "colons are forbidden from entities names '{name}'\n"
            ));
        }
        if self.skip_blanks() == 0 {
            self.fatal("Space required after the entity name\n");
        }
        let pct = if pe { "% " } else { "" };
        let mut dump = None;
        let mut entity = None;
        if self.c() == b'"' || self.c() == b'\'' {
            let v = self.parse_entity_value();
            if let Some((val, orig)) = v {
                let mut d = format!("<!ENTITY {pct}{name} ");
                crate::tree::quoted(&mut d, &orig);
                d.push_str(">\n");
                dump = Some(d);
                entity = Some(Entity {
                    kind: EntKind::Internal,
                    value: val,
                });
            }
        } else {
            let (uri, pubid) = self.parse_external_id();
            if uri.is_none() && pubid.is_none() {
                self.fatal("Entity value required\n");
            }
            if let Some(u) = &uri {
                if !valid_uri(u) {
                    self.report(DiagKind::Error, &format!("Invalid URI: {u}\n"));
                } else if u.contains('#') {
                    self.fatal("Fragment not allowed\n");
                }
            }
            let mut d = format!("<!ENTITY {pct}{name}");
            match &pubid {
                Some(p) => {
                    d.push_str(" PUBLIC ");
                    crate::tree::quoted(&mut d, p);
                    d.push(' ');
                    crate::tree::quoted(&mut d, uri.as_deref().unwrap_or(""));
                }
                None => {
                    d.push_str(" SYSTEM ");
                    crate::tree::quoted(&mut d, uri.as_deref().unwrap_or(""));
                }
            }
            let mut kind = EntKind::External;
            if !pe {
                if self.c() != b'>' && self.skip_blanks() == 0 {
                    self.fatal("Space required before 'NDATA'\n");
                }
                if self.looking_at("NDATA") {
                    self.pos += 5;
                    if self.skip_blanks() == 0 {
                        self.fatal("Space required after 'NDATA'\n");
                    }
                    if let Some(n) = self.parse_name() {
                        d.push_str(" NDATA ");
                        d.push_str(&n);
                    }
                    kind = EntKind::Unparsed;
                }
            }
            d.push_str(">\n");
            dump = Some(d);
            entity = Some(Entity {
                kind,
                value: String::new(),
            });
        }
        if self.halted {
            return;
        }
        self.skip_blanks();
        if self.c() != b'>' {
            self.fatal(&format!(
                "xmlParseEntityDecl: entity {name} not terminated\n"
            ));
            self.halt();
            return;
        }
        self.pos += 1;
        // SAX entityDecl: the first declaration wins
        if !self.disable_sax
            && !pe
            && let Some(e) = entity
            && !self.entities.contains_key(&name)
        {
            self.entities.insert(name, e);
            if let (Some(d), Some(Kind::DocType(dt))) = (dump, self.doctype_mut()) {
                dt.subset.push(d);
            }
        } else if pe
            && !self.disable_sax
            && let (Some(d), Some(Kind::DocType(dt))) = (dump, self.doctype_mut())
        {
            dt.subset.push(d);
        }
    }

    /// <!ELEMENT>, <!ATTLIST>, <!NOTATION>: skipped to their '>'.
    // ponytail: not checked or applied (no attribute defaults); kept for
    // the DTD dump as written. Parse them for real if a test needs it.
    fn skip_markup_decl(&mut self) {
        let b = self.pos;
        let mut q = 0u8;
        while self.c() != 0 {
            let c = self.c();
            self.pos += 1;
            if q != 0 {
                if c == q {
                    q = 0;
                }
            } else if c == b'"' || c == b'\'' {
                q = c;
            } else if c == b'>' {
                let d = String::from_utf8_lossy(&self.s[b..self.pos]).into_owned();
                if !self.disable_sax
                    && let Some(Kind::DocType(dt)) = self.doctype_mut()
                {
                    dt.subset.push(d + "\n");
                }
                return;
            }
        }
        self.fatal("DOCTYPE improperly terminated\n");
    }

    /// xmlParseInternalSubset.
    fn parse_internal_subset(&mut self) {
        self.pos += 1;
        while self.c() != b']' && !self.halted {
            let check = self.pos;
            self.skip_blanks();
            if self.c() == b'<' && self.nxt(1) == b'!' {
                if self.looking_at("<!ENTITY") {
                    self.parse_entity_decl();
                } else if self.looking_at("<!--") {
                    let before = self.doc.nodes.len();
                    self.parse_comment();
                    // comments go to the DTD dump, not the document
                    if self.doc.nodes.len() > before {
                        let id = self.doc.nodes.len() - 1;
                        if let Kind::Comment(c) = self.doc.nodes[id].kind.clone() {
                            self.doc.nodes[0].children.retain(|&x| x != id);
                            self.doc.nodes.pop();
                            if let Some(Kind::DocType(dt)) = self.doctype_mut() {
                                dt.subset.push(format!("<!--{c}-->"));
                            }
                        }
                    }
                } else if matches!(self.nxt(2), b'E' | b'A' | b'N') {
                    self.skip_markup_decl();
                }
            } else if self.c() == b'<' && self.nxt(1) == b'?' {
                self.parse_pi();
            }
            // xmlParsePEReference
            if self.c() == b'%' {
                self.pos += 1;
                match self.parse_name() {
                    None => self.fatal("PEReference: no name\n"),
                    Some(_) if self.c() != b';' => self.fatal("PEReference: expecting ';'\n"),
                    Some(_) => {
                        self.pos += 1;
                        self.has_pe_refs = true;
                    }
                }
            }
            if self.pos == check {
                self.fatal(
                    "internal error: xmlParseInternalSubset: error detected in Markup declaration\n\n",
                );
                break;
            }
        }
        if self.c() == b']' {
            self.pos += 1;
            self.skip_blanks();
        }
        if self.c() != b'>' {
            return self.fatal("DOCTYPE improperly terminated\n");
        }
        self.pos += 1;
    }

    /// xmlParseDocument.
    pub fn parse_document(&mut self) {
        if self.s.is_empty() {
            // xmlCtxtReadDoc on "" fails twice before parsing anything
            self.fatal("switching encoding : no input\n");
            self.fatal("Document is empty\n");
            return;
        }
        if self.looking_at("<?xml") && is_blank(self.nxt(5)) {
            self.parse_xml_decl();
            if self.halted {
                return;
            }
            self.standalone = self.doc.standalone;
            self.skip_blanks();
        }
        self.parse_misc();
        if self.looking_at("<!DOCTYPE") {
            self.in_subset = true;
            self.parse_doctype_decl();
            if self.c() == b'[' {
                self.parse_internal_subset();
                if self.halted {
                    return;
                }
            }
            self.in_subset = false;
            self.parse_misc();
        }
        if self.c() != b'<' {
            self.fatal("Start tag expected, '<' not found\n");
        } else {
            self.parse_element();
            self.parse_misc();
            if self.c() != 0 {
                self.fatal("Extra content at the end of the document\n");
            }
        }
    }
}
