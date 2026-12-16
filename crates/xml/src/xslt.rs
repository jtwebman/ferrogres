//! XSLT 1.0 on the crate's tree and XPath engine: what contrib xml2's
//! `xslt_process` uses plus the core around it, giving libxslt 1.1's output
//! (xsltParseStylesheetDoc, xsltApplyStylesheetUser, xsltSaveResultToString).
//!
//! Covered: xsl:stylesheet/transform and simplified stylesheets; template
//! (match, name, mode, priority) and the built-in rules; apply-templates,
//! call-template, with-param, param, variable; value-of, copy, copy-of,
//! element, attribute, text, comment, processing-instruction; for-each,
//! sort, if, choose; message terminate="yes"; extension elements (their
//! xsl:fallback, else an error); strip-space/preserve-space; output
//! (method xml/text, indent, omit-xml-declaration, encoding, standalone,
//! version). Not covered: import/include, key, number, attribute sets,
//! namespace-alias, decimal-format, document(), method html,
//! disable-output-escaping.

use crate::parser::{is_name_char, is_name_start};
use crate::tree::{Attr, Document, Element, Escape, Kind, NodeId, Saver};
use crate::xpath::{
    Env, Pattern, Value, XDoc, XNode, XPath, compile_msg, string_to_number, value_bool,
    value_string,
};
use errors::{PgError, Result, args, error, sqlstate};

const XSLT_NS: &str = "http://www.w3.org/1999/XSL/Transform";
/// libxslt's maxTemplateDepth.
const MAX_DEPTH: usize = 3000;

/// A failure, with libxml's XPath message for the DETAIL when there is one
/// (libxslt's own errors don't reach xml.c's error handler).
type R<T> = std::result::Result<T, Option<&'static str>>;

/// Namespace prefixes in scope (prefix, URI).
type Ns = Vec<(String, String)>;
type NsDecls = Vec<(Option<String>, String)>;

/// An XPath expression with the prefixes in scope where it was written.
struct Expr {
    xp: XPath,
    ns: Ns,
}

enum Part {
    Lit(String),
    Expr(Expr),
}

/// An attribute value template.
struct Avt(Vec<Part>);

/// Where xsl:element and xsl:attribute resolve a prefix.
struct Scope {
    ns: Ns,
    default: Option<String>,
}

impl Scope {
    fn resolve(&self, prefix: Option<&str>, element: bool) -> R<String> {
        match prefix {
            Some("xml") => Ok(crate::parser::XML_NS.into()),
            Some(p) => (self.ns.iter().rev())
                .find(|(q, _)| q == p)
                .map(|(_, u)| u.clone())
                .ok_or(None),
            None if element => Ok(self.default.clone().unwrap_or_default()),
            None => Ok(String::new()),
        }
    }
}

struct Var {
    name: String,
    select: Option<Expr>,
    body: Vec<Inst>,
}

struct Sort {
    select: Expr,
    number: bool,
    descending: bool,
}

struct Lre {
    prefix: Option<String>,
    name: String,
    uri: String,
    ns: NsDecls,
    /// (prefix, local name, namespace URI, value)
    attrs: Vec<(Option<String>, String, String, Avt)>,
    /// At the top of a template body: gets the template's namespaces.
    top: bool,
    body: Vec<Inst>,
}

enum Inst {
    Text(String),
    Lre(Box<Lre>),
    ApplyTemplates {
        select: Option<Expr>,
        mode: Option<String>,
        sorts: Vec<Sort>,
        params: Vec<Var>,
    },
    CallTemplate {
        name: String,
        params: Vec<Var>,
    },
    ValueOf(Expr),
    CopyOf(Expr),
    Copy(Vec<Inst>),
    Element {
        name: Avt,
        ns: Option<Avt>,
        scope: Scope,
        body: Vec<Inst>,
    },
    Attribute {
        name: Avt,
        ns: Option<Avt>,
        scope: Scope,
        body: Vec<Inst>,
    },
    Comment(Vec<Inst>),
    Pi(Avt, Vec<Inst>),
    ForEach {
        select: Expr,
        sorts: Vec<Sort>,
        body: Vec<Inst>,
    },
    /// xsl:choose; xsl:if is one branch, xsl:otherwise has no test.
    Choose(Vec<(Option<Expr>, Vec<Inst>)>),
    Variable(Var),
    Param(Var),
    Seq(Vec<Inst>),
    /// An instruction that fails the transformation when instantiated.
    Fail,
}

struct Template {
    body: Vec<Inst>,
    /// xsltGetInheritedNsList: the template's namespaces, minus excluded.
    inherited: NsDecls,
}

struct Rule {
    pat: Pattern,
    ns: Ns,
    prio: f64,
    mode: Option<String>,
    t: usize,
}

/// An xsl:strip-space (strip) or xsl:preserve-space name test.
struct SpaceTest {
    /// None: any namespace (`*`).
    uri: Option<String>,
    /// None: any name (`*`, `p:*`).
    local: Option<String>,
    strip: bool,
}

impl SpaceTest {
    fn prio(&self) -> f64 {
        match (&self.uri, &self.local) {
            (_, Some(_)) => 0.0,
            (Some(_), None) => -0.25,
            (None, None) => -0.5,
        }
    }
}

#[derive(Default)]
struct Output {
    text: bool,
    indent: bool,
    omit_decl: bool,
    encoding: Option<String>,
    standalone: Option<bool>,
    version: Option<String>,
}

/// A compiled stylesheet.
pub struct Stylesheet {
    templates: Vec<Template>,
    rules: Vec<Rule>,
    named: Vec<(String, usize)>,
    /// Top-level xsl:param / xsl:variable, in document order.
    globals: Vec<Var>,
    root_ns: Ns,
    space: Vec<SpaceTest>,
    out: Output,
}

fn blank(s: &str) -> bool {
    s.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
}

fn ncname_ok(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f != ':' && is_name_start(f as u32))
        && c.all(|x| x != ':' && is_name_char(x as u32))
}

fn qname_ok(s: &str) -> bool {
    match s.split_once(':') {
        Some((p, l)) => ncname_ok(p) && ncname_ok(l),
        None => ncname_ok(s),
    }
}

fn split_qname(s: &str) -> (Option<String>, String) {
    match s.split_once(':') {
        Some((p, l)) => (Some(p.into()), l.into()),
        None => (None, s.into()),
    }
}

/// xml:space on `id` or its nearest ancestor says "preserve".
fn space_preserve(d: &XDoc, id: NodeId) -> bool {
    let mut cur = Some(id);
    while let Some(n) = cur {
        if let Kind::Element(e) = &d.doc.nodes[n].kind
            && let Some(a) =
                (e.attrs.iter()).find(|a| a.prefix.as_deref() == Some("xml") && a.name == "space")
        {
            return a.value == "preserve";
        }
        cur = d.doc.nodes[n].parent;
    }
    false
}

fn text_of(doc: &Document, id: NodeId, out: &mut String) {
    for &c in &doc.nodes[id].children {
        match &doc.nodes[c].kind {
            Kind::Text(t) | Kind::CData(t) => out.push_str(t),
            Kind::Element(_) => text_of(doc, c, out),
            _ => {}
        }
    }
}

// ---- compilation ----

struct Compiler<'a> {
    d: &'a XDoc,
    /// Namespace URIs kept out of the result (the XSLT namespace,
    /// exclude-result-prefixes, extension-element-prefixes).
    excluded: Vec<String>,
    ext: Vec<String>,
}

impl Compiler<'_> {
    fn el(&self, id: NodeId) -> Option<&Element> {
        match &self.d.doc.nodes[id].kind {
            Kind::Element(e) => Some(e),
            _ => None,
        }
    }

    fn children(&self, id: NodeId) -> &[NodeId] {
        &self.d.doc.nodes[id].children
    }

    fn uri(&self, id: NodeId) -> &str {
        self.el(id)
            .and_then(|e| self.d.lookup_ns(id, e.prefix.as_deref()))
            .unwrap_or("")
    }

    /// The local name of an XSLT element.
    fn xsl(&self, id: NodeId) -> Option<&str> {
        let e = self.el(id)?;
        (self.uri(id) == XSLT_NS).then_some(e.name.as_str())
    }

    fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        let e = self.el(id)?;
        (e.attrs.iter())
            .find(|a| a.prefix.is_none() && a.name == name)
            .map(|a| a.value.as_str())
    }

    fn ns(&self, id: NodeId) -> Ns {
        (self.d.ns_axis(id).into_iter())
            .filter_map(|(p, u)| Some((p?, u)))
            .collect()
    }

    fn expr(&self, id: NodeId, src: &str) -> R<Expr> {
        Ok(Expr {
            xp: compile_msg(src).map_err(Some)?,
            ns: self.ns(id),
        })
    }

    fn req_expr(&self, id: NodeId, attr: &str) -> R<Expr> {
        self.expr(id, self.attr(id, attr).ok_or(None)?)
    }

    fn avt(&self, id: NodeId, src: &str) -> R<Avt> {
        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut rest = src;
        while let Some(c) = rest.chars().next() {
            if rest.starts_with("{{") || rest.starts_with("}}") {
                lit.push(c);
                rest = &rest[2..];
            } else if c == '{' {
                // the expression ends at the first '}' outside a literal
                let mut quote = None;
                let end = (rest.char_indices().skip(1))
                    .find(|&(_, ch)| match quote {
                        Some(q) => {
                            if ch == q {
                                quote = None;
                            }
                            false
                        }
                        None if ch == '"' || ch == '\'' => {
                            quote = Some(ch);
                            false
                        }
                        None => ch == '}',
                    })
                    .map(|(i, _)| i)
                    .ok_or(None)?;
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                parts.push(Part::Expr(self.expr(id, &rest[1..end])?));
                rest = &rest[end + 1..];
            } else {
                lit.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
        if !lit.is_empty() || parts.is_empty() {
            parts.push(Part::Lit(lit));
        }
        Ok(Avt(parts))
    }

    /// Prefixes (`#default` for the default namespace) as URIs.
    fn uris(&self, id: NodeId, list: &str) -> R<Vec<String>> {
        (list.split_whitespace())
            .map(|p| {
                let p = (p != "#default").then_some(p);
                (self.d.lookup_ns(id, p).map(str::to_string)).ok_or(None)
            })
            .collect()
    }

    fn sheet(mut self) -> R<Stylesheet> {
        let root = self.d.doc.root_element().ok_or(None)?;
        let mut ss = Stylesheet {
            templates: Vec::new(),
            rules: Vec::new(),
            named: Vec::new(),
            globals: Vec::new(),
            root_ns: self.ns(root),
            space: Vec::new(),
            out: Output::default(),
        };
        self.excluded.push(XSLT_NS.into());
        match self.xsl(root) {
            Some("stylesheet" | "transform") => {
                if let Some(v) = self.attr(root, "extension-element-prefixes") {
                    self.ext = self.uris(root, v)?;
                    self.excluded.extend(self.ext.clone());
                }
                if let Some(v) = self.attr(root, "exclude-result-prefixes") {
                    let u = self.uris(root, v)?;
                    self.excluded.extend(u);
                }
                for &c in self.children(root) {
                    self.top_level(c, &mut ss)?;
                }
            }
            Some(_) => return Err(None),
            None => {
                // a literal result element as the stylesheet (xsl:version)
                let e = self.el(root).ok_or(None)?;
                let simplified = e.attrs.iter().any(|a| {
                    a.name == "version"
                        && self.d.lookup_ns(root, a.prefix.as_deref()) == Some(XSLT_NS)
                });
                if !simplified {
                    return Err(None);
                }
                ss.templates.push(Template {
                    body: vec![self.lre(root, false)?],
                    inherited: Vec::new(),
                });
                let (pat, prio) = (compile_msg("/").ok())
                    .and_then(|x| x.patterns())
                    .and_then(|mut p| p.pop())
                    .ok_or(None)?;
                ss.rules.push(Rule {
                    pat,
                    ns: Vec::new(),
                    prio,
                    mode: None,
                    t: 0,
                });
            }
        }
        Ok(ss)
    }

    fn top_level(&self, c: NodeId, ss: &mut Stylesheet) -> R<()> {
        match &self.d.doc.nodes[c].kind {
            Kind::Text(t) if blank(t) => return Ok(()),
            Kind::Text(_) | Kind::CData(_) => return Err(None),
            Kind::Element(_) => {}
            _ => return Ok(()),
        }
        match self.xsl(c) {
            Some("template") => self.template(c, ss)?,
            Some("param" | "variable") => ss.globals.push(self.var(c)?),
            Some("output") => {
                let o = &mut ss.out;
                if let Some(m) = self.attr(c, "method") {
                    // ponytail: html serializes as xml
                    o.text = m == "text";
                }
                if let Some(v) = self.attr(c, "indent") {
                    o.indent = v == "yes";
                }
                if let Some(v) = self.attr(c, "omit-xml-declaration") {
                    o.omit_decl = v == "yes";
                }
                if let Some(v) = self.attr(c, "standalone") {
                    o.standalone = Some(v == "yes");
                }
                if let Some(v) = self.attr(c, "encoding") {
                    o.encoding = Some(v.into());
                }
                if let Some(v) = self.attr(c, "version") {
                    o.version = Some(v.into());
                }
            }
            Some(k @ ("strip-space" | "preserve-space")) => {
                for t in self.attr(c, "elements").ok_or(None)?.split_whitespace() {
                    let (prefix, local) = split_qname(t);
                    let uri = match prefix {
                        None if local == "*" => None,
                        p => Some(
                            (self.d.lookup_ns(c, p.as_deref()).map(str::to_string))
                                .or(p.is_none().then(String::new))
                                .ok_or(None)?,
                        ),
                    };
                    ss.space.push(SpaceTest {
                        uri,
                        local: (local != "*").then_some(local),
                        strip: k == "strip-space",
                    });
                }
            }
            Some(_) => return Err(None),
            // top-level elements in another namespace are ignored
            None if self.uri(c).is_empty() => return Err(None),
            None => {}
        }
        Ok(())
    }

    fn template(&self, c: NodeId, ss: &mut Stylesheet) -> R<()> {
        let pattern = self.attr(c, "match");
        let name = self.attr(c, "name");
        if pattern.is_none() && name.is_none() {
            return Err(None);
        }
        let t = ss.templates.len();
        // xmlGetNsList: innermost declarations first, one per prefix
        let mut inherited: NsDecls = Vec::new();
        let mut cur = Some(c);
        while let Some(n) = cur {
            if let Some(e) = self.el(n) {
                for (p, u) in &e.ns {
                    if !inherited.iter().any(|(q, _)| q == p) {
                        inherited.push((p.clone(), u.clone()));
                    }
                }
            }
            cur = self.d.doc.nodes[n].parent;
        }
        inherited.retain(|(_, u)| !self.excluded.contains(u));
        ss.templates.push(Template {
            body: self.body(c, true)?,
            inherited,
        });
        if let Some(n) = name {
            ss.named.push((n.into(), t));
        }
        if let Some(m) = pattern {
            // libxslt's pattern compiler reports no XPath DETAIL
            let alts = (compile_msg(m).ok())
                .and_then(|x| x.patterns())
                .ok_or(None)?;
            let prio = self.attr(c, "priority").map(string_to_number);
            let mode = self.attr(c, "mode").map(str::to_string);
            for (pat, p) in alts {
                ss.rules.push(Rule {
                    pat,
                    ns: self.ns(c),
                    prio: prio.unwrap_or(p),
                    mode: mode.clone(),
                    t,
                });
            }
        }
        Ok(())
    }

    /// A sequence constructor: the children of `id`, whitespace-only text
    /// dropped unless xml:space="preserve".
    fn body(&self, id: NodeId, top: bool) -> R<Vec<Inst>> {
        let preserve = space_preserve(self.d, id);
        let mut out = Vec::new();
        for &c in self.children(id) {
            match &self.d.doc.nodes[c].kind {
                Kind::Text(t) if preserve || !blank(t) => out.push(Inst::Text(t.clone())),
                Kind::CData(t) => out.push(Inst::Text(t.clone())),
                Kind::Element(_) => out.extend(self.inst(c, top)?),
                _ => {}
            }
        }
        Ok(out)
    }

    fn var(&self, c: NodeId) -> R<Var> {
        Ok(Var {
            name: self.attr(c, "name").ok_or(None)?.into(),
            select: (self.attr(c, "select").map(|s| self.expr(c, s))).transpose()?,
            body: self.body(c, false)?,
        })
    }

    fn sorts(&self, id: NodeId) -> R<Vec<Sort>> {
        (self.children(id).iter())
            .filter(|&&c| self.xsl(c) == Some("sort"))
            .map(|&c| {
                Ok(Sort {
                    select: self.expr(c, self.attr(c, "select").unwrap_or("."))?,
                    number: self.attr(c, "data-type") == Some("number"),
                    descending: self.attr(c, "order") == Some("descending"),
                })
            })
            .collect()
    }

    fn with_params(&self, id: NodeId) -> R<Vec<Var>> {
        (self.children(id).iter())
            .filter(|&&c| self.xsl(c) == Some("with-param"))
            .map(|&c| self.var(c))
            .collect()
    }

    fn name_avt(&self, c: NodeId) -> R<Avt> {
        let avt = self.avt(c, self.attr(c, "name").ok_or(None)?)?;
        if let [Part::Lit(n)] = &avt.0[..]
            && (!qname_ok(n) || n == "xmlns")
        {
            return Err(None);
        }
        Ok(avt)
    }

    fn inst(&self, c: NodeId, top: bool) -> R<Option<Inst>> {
        let Some(k) = self.xsl(c) else {
            if self.ext.iter().any(|u| u == self.uri(c)) {
                // an extension element: its xsl:fallback, else an error
                // (libxslt implements none we allow)
                let fb: Vec<NodeId> = (self.children(c).iter().copied())
                    .filter(|&x| self.xsl(x) == Some("fallback"))
                    .collect();
                if fb.is_empty() {
                    return Ok(Some(Inst::Fail));
                }
                let mut body = Vec::new();
                for f in fb {
                    body.extend(self.body(f, false)?);
                }
                return Ok(Some(Inst::Seq(body)));
            }
            return self.lre(c, top).map(Some);
        };
        let opt_expr = |a: &str| (self.attr(c, a).map(|s| self.expr(c, s))).transpose();
        let scope = || Scope {
            ns: self.ns(c),
            default: self.d.lookup_ns(c, None).map(str::to_string),
        };
        Ok(Some(match k {
            "apply-templates" => Inst::ApplyTemplates {
                select: opt_expr("select")?,
                mode: self.attr(c, "mode").map(str::to_string),
                sorts: self.sorts(c)?,
                params: self.with_params(c)?,
            },
            "call-template" => Inst::CallTemplate {
                name: self.attr(c, "name").ok_or(None)?.into(),
                params: self.with_params(c)?,
            },
            "value-of" => Inst::ValueOf(self.req_expr(c, "select")?),
            "copy-of" => Inst::CopyOf(self.req_expr(c, "select")?),
            "copy" => Inst::Copy(self.body(c, false)?),
            "element" | "attribute" => {
                let name = self.name_avt(c)?;
                let ns = (self.attr(c, "namespace").map(|s| self.avt(c, s))).transpose()?;
                let body = self.body(c, false)?;
                if k == "element" {
                    Inst::Element {
                        name,
                        ns,
                        scope: scope(),
                        body,
                    }
                } else {
                    Inst::Attribute {
                        name,
                        ns,
                        scope: scope(),
                        body,
                    }
                }
            }
            "text" => {
                let mut s = String::new();
                for &x in self.children(c) {
                    if let Kind::Text(t) | Kind::CData(t) = &self.d.doc.nodes[x].kind {
                        s.push_str(t);
                    }
                }
                if s.is_empty() {
                    return Ok(None);
                }
                Inst::Text(s)
            }
            "for-each" => Inst::ForEach {
                select: self.req_expr(c, "select")?,
                sorts: self.sorts(c)?,
                body: self.body(c, false)?,
            },
            "if" => Inst::Choose(vec![(
                Some(self.req_expr(c, "test")?),
                self.body(c, false)?,
            )]),
            "choose" => {
                let mut branches = Vec::new();
                for &x in self.children(c) {
                    match self.xsl(x) {
                        Some("when") => {
                            branches.push((Some(self.req_expr(x, "test")?), self.body(x, false)?));
                        }
                        Some("otherwise") => branches.push((None, self.body(x, false)?)),
                        _ => {}
                    }
                }
                Inst::Choose(branches)
            }
            "variable" => Inst::Variable(self.var(c)?),
            "param" => Inst::Param(self.var(c)?),
            "comment" => Inst::Comment(self.body(c, false)?),
            "processing-instruction" => Inst::Pi(
                self.avt(c, self.attr(c, "name").ok_or(None)?)?,
                self.body(c, false)?,
            ),
            "message" if self.attr(c, "terminate") == Some("yes") => Inst::Fail,
            "number" | "apply-imports" => Inst::Fail,
            // sort, with-param and fallback belong to their parent;
            // unknown XSLT elements are ignored, as libxslt does
            _ => return Ok(None),
        }))
    }

    fn lre(&self, c: NodeId, top: bool) -> R<Inst> {
        let e = self.el(c).ok_or(None)?;
        let ns = (e.ns.iter())
            .filter(|(p, u)| !(p.is_some() && self.excluded.contains(u)) && u != XSLT_NS)
            .cloned()
            .collect();
        let mut attrs = Vec::new();
        for a in &e.attrs {
            let uri = match &a.prefix {
                Some(p) => self.d.lookup_ns(c, Some(p)).unwrap_or(""),
                None => "",
            };
            if uri != XSLT_NS {
                attrs.push((
                    a.prefix.clone(),
                    a.name.clone(),
                    uri.into(),
                    self.avt(c, &a.value)?,
                ));
            }
        }
        Ok(Inst::Lre(Box::new(Lre {
            prefix: e.prefix.clone(),
            name: e.name.clone(),
            uri: self.uri(c).into(),
            ns,
            attrs,
            top,
            body: self.body(c, false)?,
        })))
    }
}

// ---- transformation ----

/// A variable's value: an XPath object or a result tree fragment.
#[derive(Clone)]
enum Val {
    X(Value),
    Rtf(Document),
}

impl Val {
    fn value(&self) -> Value {
        match self {
            Val::X(v) => v.clone(),
            Val::Rtf(doc) => {
                let mut s = String::new();
                text_of(doc, 0, &mut s);
                Value::Str(s)
            }
        }
    }
}

#[derive(Default)]
struct Frame {
    locals: Vec<(String, Val)>,
    passed: Vec<(String, Val)>,
    t: Option<usize>,
}

#[derive(Clone, Copy)]
struct Ctx {
    node: XNode,
    pos: usize,
    size: usize,
}

struct Run<'a> {
    ss: &'a Stylesheet,
    d: &'a XDoc,
    out: Document,
    globals: Vec<(String, Val)>,
    depth: usize,
}

impl Run<'_> {
    fn lookup<'f>(&'f self, f: &'f Frame, name: &str) -> Option<&'f Val> {
        (f.locals.iter().rev())
            .chain(self.globals.iter().rev())
            .find(|(n, _)| n == name)
            .map(|(_, v)| v)
    }

    fn eval(&self, e: &Expr, c: Ctx, f: &Frame) -> R<Value> {
        let vars = |name: &str| self.lookup(f, name).map(Val::value);
        let env = Env {
            vars: &vars,
            current: c.node,
        };
        (e.xp.eval_env(self.d, &e.ns, (c.node, c.pos, c.size), &env)).map_err(|m| {
            // the stack ran out inside the expression: no detail, as in enter()
            (m != crate::xpath::RECURSION_ERR).then_some(m)
        })
    }

    fn string(&self, e: &Expr, c: Ctx, f: &Frame) -> R<String> {
        Ok(value_string(self.d, &self.eval(e, c, f)?))
    }

    fn nodes(&self, e: &Expr, c: Ctx, f: &Frame) -> R<Vec<XNode>> {
        match self.eval(e, c, f)? {
            Value::Nodes(n) => Ok(n),
            _ => Err(None),
        }
    }

    fn avt(&self, a: &Avt, c: Ctx, f: &Frame) -> R<String> {
        let mut s = String::new();
        for p in &a.0 {
            match p {
                Part::Lit(l) => s.push_str(l),
                Part::Expr(e) => s.push_str(&self.string(e, c, f)?),
            }
        }
        Ok(s)
    }

    fn children(&self, n: XNode) -> Vec<XNode> {
        match n {
            XNode::Node(id) => (self.d.doc.nodes[id].children.iter())
                .map(|&c| XNode::Node(c))
                .collect(),
            _ => Vec::new(),
        }
    }

    // -- the result tree --

    fn text(&mut self, at: NodeId, s: &str) {
        if !s.is_empty() {
            self.out.add_text(at, s);
        }
    }

    fn new_element(&mut self, at: NodeId, prefix: Option<String>, name: String) -> NodeId {
        self.out.add(
            at,
            Kind::Element(Element {
                prefix,
                name,
                ns: Vec::new(),
                attrs: Vec::new(),
            }),
        )
    }

    /// The URI `prefix` is bound to at result node `id` ("" when none).
    fn out_ns(&self, id: NodeId, prefix: Option<&str>) -> &str {
        let mut cur = Some(id);
        while let Some(n) = cur {
            if let Kind::Element(e) = &self.out.nodes[n].kind
                && let Some((_, u)) = e.ns.iter().find(|(p, _)| p.as_deref() == prefix)
            {
                return u;
            }
            cur = self.out.nodes[n].parent;
        }
        ""
    }

    /// Declare `prefix` as `uri` on result element `el` unless that binding
    /// is already in scope (xsltCopyNamespaceList, xsltGetNamespace).
    fn declare(&mut self, el: NodeId, prefix: Option<&str>, uri: &str) {
        if prefix == Some("xml") || (prefix.is_some() && uri.is_empty()) {
            return;
        }
        if self.out_ns(el, prefix) == uri {
            return;
        }
        if let Kind::Element(e) = &mut self.out.nodes[el].kind
            && !e.ns.iter().any(|(p, _)| p.as_deref() == prefix)
        {
            e.ns.push((prefix.map(str::to_string), uri.into()));
        }
    }

    /// Add an attribute to result element `el`; an error once `el` has
    /// children or when it is not an element.
    fn set_attr(
        &mut self,
        el: NodeId,
        prefix: Option<String>,
        name: String,
        uri: &str,
        value: String,
    ) -> R<()> {
        if !matches!(self.out.nodes[el].kind, Kind::Element(_))
            || !self.out.nodes[el].children.is_empty()
        {
            return Err(None);
        }
        self.declare(el, prefix.as_deref(), uri);
        if let Kind::Element(e) = &mut self.out.nodes[el].kind {
            match e
                .attrs
                .iter_mut()
                .find(|a| a.prefix == prefix && a.name == name)
            {
                Some(a) => a.value = value,
                None => e.attrs.push(Attr {
                    prefix,
                    name,
                    value,
                }),
            }
        }
        Ok(())
    }

    /// Copy source node `n` under `at`: deep for xsl:copy-of, shallow for
    /// xsl:copy. Returns the new element (or `at`).
    fn copy(&mut self, n: XNode, at: NodeId, deep: bool) -> R<NodeId> {
        let d = self.d;
        match n {
            XNode::Node(id) => match &d.doc.nodes[id].kind {
                Kind::Document => {
                    if deep {
                        for &c in &d.doc.nodes[id].children {
                            self.copy(XNode::Node(c), at, true)?;
                        }
                    }
                    Ok(at)
                }
                Kind::Element(e) => {
                    let el = self.new_element(at, e.prefix.clone(), e.name.clone());
                    for (p, u) in &e.ns {
                        if deep {
                            // xsltCopyNamespaceListInternal
                            if let Kind::Element(x) = &mut self.out.nodes[el].kind
                                && !x.ns.iter().any(|(q, _)| q == p)
                            {
                                x.ns.push((p.clone(), u.clone()));
                            }
                        } else {
                            self.declare(el, p.as_deref(), u);
                        }
                    }
                    let uri = d.lookup_ns(id, e.prefix.as_deref()).unwrap_or("");
                    self.declare(el, e.prefix.as_deref(), uri);
                    if deep {
                        for i in 0..e.attrs.len() {
                            self.copy(XNode::Attr(id, i), el, true)?;
                        }
                        for &c in &d.doc.nodes[id].children {
                            self.copy(XNode::Node(c), el, true)?;
                        }
                    }
                    Ok(el)
                }
                Kind::Text(t) | Kind::CData(t) => {
                    self.text(at, t);
                    Ok(at)
                }
                k @ (Kind::Comment(_) | Kind::Pi { .. } | Kind::EntityRef(_)) => {
                    self.out.add(at, k.clone());
                    Ok(at)
                }
                Kind::DocType(_) => Ok(at),
            },
            XNode::Attr(e, i) => {
                let Kind::Element(el) = &d.doc.nodes[e].kind else {
                    return Ok(at);
                };
                let a = &el.attrs[i];
                let uri = (a.prefix.as_deref())
                    .and_then(|p| d.lookup_ns(e, Some(p)))
                    .unwrap_or("");
                self.set_attr(at, a.prefix.clone(), a.name.clone(), uri, a.value.clone())?;
                Ok(at)
            }
            XNode::Ns(e, k) => {
                let (p, u) = d.ns_axis(e).swap_remove(k);
                if matches!(self.out.nodes[at].kind, Kind::Element(_)) {
                    self.declare(at, p.as_deref(), &u);
                }
                Ok(at)
            }
        }
    }

    /// Instantiate `body` into a fresh result tree fragment.
    fn fragment(&mut self, body: &[Inst], c: Ctx, f: &mut Frame) -> R<Document> {
        let saved = std::mem::take(&mut self.out);
        let r = self.exec(body, c, f, 0);
        let frag = std::mem::replace(&mut self.out, saved);
        r.map(|()| frag)
    }

    fn string_of(&mut self, body: &[Inst], c: Ctx, f: &mut Frame) -> R<String> {
        let frag = self.fragment(body, c, f)?;
        let mut s = String::new();
        text_of(&frag, 0, &mut s);
        Ok(s)
    }

    fn var_value(&mut self, v: &Var, c: Ctx, f: &mut Frame) -> R<Val> {
        Ok(match &v.select {
            Some(e) => Val::X(self.eval(e, c, f)?),
            None if v.body.is_empty() => Val::X(Value::Str(String::new())),
            None => Val::Rtf(self.fragment(&v.body, c, f)?),
        })
    }

    fn params(&mut self, ps: &[Var], c: Ctx, f: &mut Frame) -> R<Vec<(String, Val)>> {
        let mut out = Vec::new();
        for p in ps {
            let v = self.var_value(p, c, f)?;
            out.push((p.name.clone(), v));
        }
        Ok(out)
    }

    fn sort(&self, nodes: Vec<XNode>, sorts: &[Sort], f: &Frame) -> R<Vec<XNode>> {
        if sorts.is_empty() {
            return Ok(nodes);
        }
        let size = nodes.len();
        let mut keyed = Vec::with_capacity(size);
        for (i, &n) in nodes.iter().enumerate() {
            let c = Ctx {
                node: n,
                pos: i + 1,
                size,
            };
            let keys = (sorts.iter())
                .map(|s| self.string(&s.select, c, f))
                .collect::<R<Vec<String>>>()?;
            keyed.push((keys, n));
        }
        // xsltDefaultSortFunction: byte order, NaN before numbers
        keyed.sort_by(|a, b| {
            for (k, s) in sorts.iter().enumerate() {
                let o = if s.number {
                    let (x, y) = (string_to_number(&a.0[k]), string_to_number(&b.0[k]));
                    match (x.is_nan(), y.is_nan()) {
                        (true, true) => std::cmp::Ordering::Equal,
                        (true, false) => std::cmp::Ordering::Less,
                        (false, true) => std::cmp::Ordering::Greater,
                        _ => x.total_cmp(&y),
                    }
                } else {
                    a.0[k].cmp(&b.0[k])
                };
                let o = if s.descending { o.reverse() } else { o };
                if o.is_ne() {
                    return o;
                }
            }
            std::cmp::Ordering::Equal
        });
        Ok(keyed.into_iter().map(|(_, n)| n).collect())
    }

    // -- templates --

    /// The template rule for `n` in `mode`: highest priority, the last one
    /// on a tie.
    fn find(&self, n: XNode, mode: Option<&str>) -> R<Option<usize>> {
        let f = Frame::default();
        let vars = |name: &str| self.lookup(&f, name).map(Val::value);
        let env = Env {
            vars: &vars,
            current: n,
        };
        let mut best: Option<(f64, usize)> = None;
        for r in &self.ss.rules {
            if r.mode.as_deref() != mode || best.is_some_and(|(p, _)| r.prio < p) {
                continue;
            }
            if r.pat.matches(self.d, &r.ns, &env, n).map_err(Some)? {
                best = Some((r.prio, r.t));
            }
        }
        Ok(best.map(|(_, t)| t))
    }

    fn enter(&mut self) -> R<()> {
        self.depth += 1;
        // libxslt's limit, or ours when the thread's stack runs out first
        if self.depth > MAX_DEPTH || errors::stack::stack_is_too_deep() {
            return Err(None);
        }
        Ok(())
    }

    fn call(&mut self, t: usize, c: Ctx, passed: Vec<(String, Val)>, at: NodeId) -> R<()> {
        self.enter()?;
        let mut f = Frame {
            locals: Vec::new(),
            passed,
            t: Some(t),
        };
        let ss = self.ss;
        let r = self.exec(&ss.templates[t].body, c, &mut f, at);
        self.depth -= 1;
        r
    }

    fn apply(
        &mut self,
        nodes: Vec<XNode>,
        mode: Option<&str>,
        params: &[(String, Val)],
        at: NodeId,
    ) -> R<()> {
        let size = nodes.len();
        for (i, &n) in nodes.iter().enumerate() {
            let c = Ctx {
                node: n,
                pos: i + 1,
                size,
            };
            match self.find(n, mode)? {
                Some(t) => self.call(t, c, params.to_vec(), at)?,
                None => self.builtin(c, mode, at)?,
            }
        }
        Ok(())
    }

    /// The built-in template rules.
    fn builtin(&mut self, c: Ctx, mode: Option<&str>, at: NodeId) -> R<()> {
        let d = self.d;
        match c.node {
            XNode::Node(id) => match &d.doc.nodes[id].kind {
                Kind::Document | Kind::Element(_) => {
                    self.enter()?;
                    let r = self.apply(self.children(c.node), mode, &[], at);
                    self.depth -= 1;
                    r
                }
                Kind::Text(t) | Kind::CData(t) => {
                    self.text(at, t);
                    Ok(())
                }
                _ => Ok(()),
            },
            XNode::Attr(..) => {
                let s = d.node_string(c.node);
                self.text(at, &s);
                Ok(())
            }
            XNode::Ns(..) => Ok(()),
        }
    }

    fn exec(&mut self, body: &[Inst], c: Ctx, f: &mut Frame, at: NodeId) -> R<()> {
        let mark = f.locals.len();
        for i in body {
            self.inst(i, c, f, at)?;
        }
        f.locals.truncate(mark);
        Ok(())
    }

    fn inst(&mut self, i: &Inst, c: Ctx, f: &mut Frame, at: NodeId) -> R<()> {
        match i {
            Inst::Text(s) => self.text(at, s),
            Inst::Lre(l) => {
                let el = self.new_element(at, l.prefix.clone(), l.name.clone());
                for (p, u) in &l.ns {
                    self.declare(el, p.as_deref(), u);
                }
                if l.top
                    && let Some(t) = f.t
                {
                    let ss = self.ss;
                    for (p, u) in &ss.templates[t].inherited {
                        self.declare(el, p.as_deref(), u);
                    }
                }
                self.declare(el, l.prefix.as_deref(), &l.uri);
                for (p, n, u, avt) in &l.attrs {
                    let v = self.avt(avt, c, f)?;
                    self.set_attr(el, p.clone(), n.clone(), u, v)?;
                }
                self.exec(&l.body, c, f, el)?;
            }
            Inst::ApplyTemplates {
                select,
                mode,
                sorts,
                params,
            } => {
                let nodes = match select {
                    Some(e) => self.nodes(e, c, f)?,
                    None => self.children(c.node),
                };
                let nodes = self.sort(nodes, sorts, f)?;
                let ps = self.params(params, c, f)?;
                self.apply(nodes, mode.as_deref(), &ps, at)?;
            }
            Inst::CallTemplate { name, params } => {
                let t = (self.ss.named.iter().rev())
                    .find(|(n, _)| n == name)
                    .map(|&(_, t)| t)
                    .ok_or(None)?;
                let ps = self.params(params, c, f)?;
                self.call(t, c, ps, at)?;
            }
            Inst::ValueOf(e) => {
                let s = self.string(e, c, f)?;
                self.text(at, &s);
            }
            Inst::CopyOf(e) => {
                if let Some(Val::Rtf(doc)) = e.xp.var_name().and_then(|v| self.lookup(f, v)) {
                    let doc = doc.clone();
                    for &ch in &doc.nodes[0].children {
                        self.out.graft(at, &doc, ch);
                    }
                    return Ok(());
                }
                match self.eval(e, c, f)? {
                    Value::Nodes(ns) => {
                        for n in ns {
                            self.copy(n, at, true)?;
                        }
                    }
                    v => {
                        let s = value_string(self.d, &v);
                        self.text(at, &s);
                    }
                }
            }
            Inst::Copy(body) => match c.node {
                XNode::Node(0) => self.exec(body, c, f, at)?,
                XNode::Node(id) if matches!(self.d.doc.nodes[id].kind, Kind::Element(_)) => {
                    let el = self.copy(c.node, at, false)?;
                    self.exec(body, c, f, el)?;
                }
                n => {
                    self.copy(n, at, false)?;
                }
            },
            Inst::Element {
                name,
                ns,
                scope,
                body,
            } => {
                let qn = self.avt(name, c, f)?;
                if !qname_ok(&qn) {
                    return Err(None);
                }
                let (prefix, local) = split_qname(&qn);
                let uri = match ns {
                    Some(a) => self.avt(a, c, f)?,
                    None => scope.resolve(prefix.as_deref(), true)?,
                };
                let el = self.new_element(at, prefix.clone(), local);
                self.declare(el, prefix.as_deref(), &uri);
                self.exec(body, c, f, el)?;
            }
            Inst::Attribute {
                name,
                ns,
                scope,
                body,
            } => {
                let value = self.string_of(body, c, f)?;
                let qn = self.avt(name, c, f)?;
                if !qname_ok(&qn) || qn == "xmlns" {
                    return Err(None);
                }
                let (prefix, local) = split_qname(&qn);
                let uri = match ns {
                    Some(a) => self.avt(a, c, f)?,
                    None => scope.resolve(prefix.as_deref(), false)?,
                };
                // ponytail: a namespace without a prefix gets no generated prefix
                let prefix = prefix.filter(|_| !uri.is_empty());
                self.set_attr(at, prefix, local, &uri, value)?;
            }
            Inst::Comment(body) => {
                let s = self.string_of(body, c, f)?;
                self.out.add(at, Kind::Comment(s));
            }
            Inst::Pi(name, body) => {
                let target = self.avt(name, c, f)?;
                let s = self.string_of(body, c, f)?;
                let data = (!s.is_empty()).then_some(s);
                self.out.add(at, Kind::Pi { target, data });
            }
            Inst::ForEach {
                select,
                sorts,
                body,
            } => {
                let nodes = self.nodes(select, c, f)?;
                let nodes = self.sort(nodes, sorts, f)?;
                let size = nodes.len();
                for (i, &node) in nodes.iter().enumerate() {
                    let c = Ctx {
                        node,
                        pos: i + 1,
                        size,
                    };
                    self.exec(body, c, f, at)?;
                }
            }
            Inst::Choose(branches) => {
                for (test, body) in branches {
                    let ok = match test {
                        Some(t) => value_bool(&self.eval(t, c, f)?),
                        None => true,
                    };
                    if ok {
                        return self.exec(body, c, f, at);
                    }
                }
            }
            Inst::Variable(v) => {
                let val = self.var_value(v, c, f)?;
                f.locals.push((v.name.clone(), val));
            }
            Inst::Param(v) => {
                let passed = (f.passed.iter().rev())
                    .find(|(n, _)| *n == v.name)
                    .map(|(_, x)| x.clone());
                let val = match passed {
                    Some(x) => x,
                    None => self.var_value(v, c, f)?,
                };
                f.locals.push((v.name.clone(), val));
            }
            Inst::Seq(body) => self.exec(body, c, f, at)?,
            Inst::Fail => return Err(None),
        }
        Ok(())
    }
}

impl Stylesheet {
    /// xsltParseStylesheetDoc: `failed to parse stylesheet`, with libxml's
    /// message as the DETAIL when an XPath expression is invalid.
    pub fn compile(d: &XDoc) -> Result<Stylesheet> {
        let c = Compiler {
            d,
            excluded: Vec::new(),
            ext: Vec::new(),
        };
        c.sheet().map_err(|m| {
            let e = error!(
                sqlstate::INVALID_ARGUMENT_FOR_XQUERY,
                "failed to parse stylesheet"
            );
            with_detail(e, m)
        })
    }

    /// xsltApplyStylesheetUser + xsltSaveResultToString: the result
    /// serialized as xsl:output says. `params` are top-level parameters,
    /// each value an XPath expression. Failure: `failed to apply
    /// stylesheet`, with libxml's message as the DETAIL for XPath errors.
    pub fn apply(&self, src: &XDoc, params: &[(&str, &str)]) -> Result<String> {
        self.run(src, params).map_err(|m| {
            let e = error!(
                sqlstate::INVALID_ARGUMENT_FOR_XQUERY,
                "failed to apply stylesheet"
            );
            with_detail(e, m)
        })
    }

    fn run(&self, src: &XDoc, params: &[(&str, &str)]) -> R<String> {
        let stripped;
        let d = if self.space.iter().any(|t| t.strip) {
            stripped = self.strip(src);
            &stripped
        } else {
            src
        };
        let mut run = Run {
            ss: self,
            d,
            out: Document::default(),
            globals: Vec::new(),
            depth: 0,
        };
        let root = Ctx {
            node: XNode::Node(0),
            pos: 1,
            size: 1,
        };
        let mut f = Frame::default();
        // xsltEvalUserParams: each a global, declared or not
        for (name, src) in params {
            let e = Expr {
                xp: compile_msg(src).map_err(Some)?,
                ns: self.root_ns.clone(),
            };
            let v = run.eval(&e, root, &f)?;
            run.globals.push((name.to_string(), Val::X(v)));
        }
        let user = run.globals.len();
        for v in &self.globals {
            if run.globals[..user].iter().any(|(n, _)| *n == v.name) {
                continue;
            }
            let val = run.var_value(v, root, &mut f)?;
            run.globals.push((v.name.clone(), val));
        }
        run.apply(vec![XNode::Node(0)], None, &[], 0)?;
        Ok(self.serialize(&run.out))
    }

    /// xsltApplyStripSpaces on a copy of the source.
    fn strip(&self, src: &XDoc) -> XDoc {
        let mut doc = src.doc.clone();
        for id in 0..doc.nodes.len() {
            let Kind::Element(e) = &doc.nodes[id].kind else {
                continue;
            };
            let uri = src.lookup_ns(id, e.prefix.as_deref()).unwrap_or("");
            let mut best: Option<(f64, bool)> = None;
            for t in &self.space {
                let hit = t.uri.as_deref().is_none_or(|u| u == uri)
                    && t.local.as_deref().is_none_or(|l| l == e.name);
                if hit && best.is_none_or(|(p, _)| t.prio() >= p) {
                    best = Some((t.prio(), t.strip));
                }
            }
            if !best.is_some_and(|(_, s)| s) || space_preserve(src, id) {
                continue;
            }
            let keep: Vec<NodeId> = (doc.nodes[id].children.iter().copied())
                .filter(|&c| !matches!(&doc.nodes[c].kind, Kind::Text(t) if blank(t)))
                .collect();
            doc.nodes[id].children = keep;
        }
        XDoc::new(doc)
    }

    /// xsltSaveResultTo.
    fn serialize(&self, out: &Document) -> String {
        let top = &out.nodes[0].children;
        if top.is_empty() {
            return String::new();
        }
        let o = &self.out;
        if o.text {
            let mut s = String::new();
            text_of(out, 0, &mut s);
            return s;
        }
        let mut s = String::new();
        if !o.omit_decl {
            s.push_str("<?xml version=\"");
            s.push_str(o.version.as_deref().unwrap_or("1.0"));
            s.push('"');
            if let Some(e) = &o.encoding {
                s.push_str(" encoding=\"");
                s.push_str(e);
                s.push('"');
            }
            match o.standalone {
                Some(true) => s.push_str(" standalone=\"yes\""),
                Some(false) => s.push_str(" standalone=\"no\""),
                None => {}
            }
            s.push_str("?>\n");
        }
        // ponytail: output stays UTF-8 whatever the declared encoding
        let mut sv = Saver {
            doc: out,
            out: s,
            format: o.indent,
            level: 0,
            esc: Escape {
                text_entities: false,
                attr_non_ascii: o.encoding.is_none(),
            },
        };
        for (i, &c) in top.iter().enumerate() {
            sv.node(c, true);
            if o.indent
                && matches!(out.nodes[c].kind, Kind::Comment(_) | Kind::DocType(_))
                && i + 1 < top.len()
            {
                sv.out.push('\n');
            }
        }
        sv.out.push('\n');
        sv.out
    }
}

fn with_detail(e: PgError, m: Option<&'static str>) -> PgError {
    match m {
        Some(m) => e.detail("%s", args![m]),
        None => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xpath::parse_document;

    fn run(doc: &str, sheet: &str, params: &[(&str, &str)]) -> std::result::Result<String, String> {
        let d = parse_document(doc, &mut Vec::new()).unwrap();
        let s = parse_document(sheet, &mut Vec::new()).unwrap();
        let fail = |e: PgError| {
            let mut m = e.message.id.to_string();
            if let Some(d) = &e.detail {
                m.push_str(": ");
                m.push_str(&d.render());
            }
            m
        };
        let ss = Stylesheet::compile(&s).map_err(fail)?;
        ss.apply(&d, params).map_err(fail)
    }

    const S: &str =
        r#"<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">"#;

    fn t(doc: &str, body: &str) -> String {
        match run(doc, &format!("{S}{body}</xsl:stylesheet>"), &[]) {
            Ok(s) | Err(s) => s,
        }
    }

    const ID: &str = r#"<xsl:template match="@*|node()"><xsl:copy><xsl:apply-templates select="@*|node()"/></xsl:copy></xsl:template>"#;

    #[test]
    fn identity_and_builtins() {
        assert_eq!(t("<aaa/>", ID), "<?xml version=\"1.0\"?>\n<aaa/>\n");
        assert_eq!(
            t("<a x=\"1\"><!--c--><?p d?>t</a>", ID),
            "<?xml version=\"1.0\"?>\n<a x=\"1\"><!--c--><?p d?>t</a>\n"
        );
        // built-in rules: text only
        assert_eq!(t("<a>t<b>u</b></a>", ""), "<?xml version=\"1.0\"?>\ntu\n");
        assert_eq!(t("<aaa/>", ""), "");
    }

    #[test]
    fn output() {
        assert_eq!(
            t("<a>t<b>u</b></a>", r#"<xsl:output method="text"/>"#),
            "tu"
        );
        let indent = r#"<xsl:output indent="yes" omit-xml-declaration="yes"/>
            <xsl:template match="/"><r><s><t/></s><u>x</u></r></xsl:template>"#;
        assert_eq!(
            t("<a/>", indent),
            "<r>\n  <s>\n    <t/>\n  </s>\n  <u>x</u>\n</r>\n"
        );
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:output encoding="UTF-8" standalone="yes"/><xsl:template match="/"><r/></xsl:template>"#
            ),
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<r/>\n"
        );
    }

    #[test]
    fn strip_space() {
        let s = format!(r#"<xsl:output indent="yes"/><xsl:strip-space elements="a"/>{ID}"#);
        assert_eq!(
            t("<a> <b> x </b> <c/> </a>", &s),
            "<?xml version=\"1.0\"?>\n<a>\n  <b> x </b>\n  <c/>\n</a>\n"
        );
        let s = format!(r#"<xsl:strip-space elements="*"/><xsl:preserve-space elements="b"/>{ID}"#);
        assert_eq!(
            t("<a> <b> </b> </a>", &s),
            "<?xml version=\"1.0\"?>\n<a><b> </b></a>\n"
        );
    }

    #[test]
    fn params() {
        let s = format!(
            r#"{S}<xsl:param name="p"/><xsl:param name="d" select="'me'"/>
            <xsl:template match="/"><r><xsl:value-of select="$p"/>|<xsl:value-of select="$d"/>|<xsl:value-of select="$q"/></r></xsl:template></xsl:stylesheet>"#
        );
        assert_eq!(
            run("<a/>", &s, &[("p", "1+2"), ("q", "\"x\"")]).unwrap(),
            "<?xml version=\"1.0\"?>\n<r>3|me|x</r>\n"
        );
        assert_eq!(
            run("<a/>", &s, &[("p", "1+")]).unwrap_err(),
            "failed to apply stylesheet: Invalid expression"
        );
        assert_eq!(
            run("<a/>", &s, &[("p", "1")]).unwrap_err(),
            "failed to apply stylesheet: Undefined variable"
        );
    }

    #[test]
    fn instructions() {
        assert_eq!(
            t(
                "<a x=\"1\"><!--c--><b><c>t</c></b></a>",
                r#"<xsl:template match="/"><r><xsl:comment>hi</xsl:comment><xsl:processing-instruction name="pi">z</xsl:processing-instruction><xsl:copy-of select="a"/><xsl:for-each select="//b|//c"><i n="{name()}" p="{position()}"><xsl:attribute name="q">v<xsl:value-of select="last()"/></xsl:attribute></i></xsl:for-each><xsl:copy-of select="1 + 2"/></r></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r><!--hi--><?pi z?><a x=\"1\"><!--c--><b><c>t</c></b></a><i n=\"b\" p=\"1\" q=\"v2\"/><i n=\"c\" p=\"2\" q=\"v2\"/>3</r>\n"
        );
        assert_eq!(
            t(
                "<a><b>1</b><b>2</b><b>3</b></a>",
                r#"<xsl:template match="/"><r><xsl:apply-templates select="a/b" mode="m"><xsl:with-param name="w" select="10"/></xsl:apply-templates><xsl:call-template name="t"><xsl:with-param name="w">7</xsl:with-param></xsl:call-template></r></xsl:template><xsl:template match="b" mode="m"><xsl:param name="w" select="0"/><xsl:if test=". &gt; 1"><x><xsl:value-of select=". + $w"/></x></xsl:if><xsl:choose><xsl:when test=". = 1">one</xsl:when><xsl:when test=". = 2">two</xsl:when><xsl:otherwise>many</xsl:otherwise></xsl:choose></xsl:template><xsl:template name="t"><xsl:param name="w"/><xsl:variable name="v" select="$w * 2"/><t><xsl:value-of select="$v"/><xsl:text>  sp  </xsl:text></t></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r>one<x>12</x>two<x>13</x>many<t>14  sp  </t></r>\n"
        );
        assert_eq!(
            t(
                "<a><b>2</b><b>10</b><b>1</b></a>",
                r#"<xsl:template match="/"><r><xsl:for-each select="a/b"><xsl:sort select="." data-type="number" order="descending"/><xsl:value-of select="."/>,</xsl:for-each><xsl:for-each select="a/b"><xsl:sort/><xsl:value-of select="."/>,</xsl:for-each></r></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r>10,2,1,1,10,2,</r>\n"
        );
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><r a="{{x}}{1+1}y"><xsl:variable name="v"><x>1</x><y>2</y></xsl:variable><xsl:copy-of select="$v"/>|<xsl:value-of select="$v"/></r></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r a=\"{x}2y\"><x>1</x><y>2</y>|12</r>\n"
        );
        // priorities: explicit, then default (a/b 0.5 over * -0.5)
        assert_eq!(
            t(
                "<a><b>1</b></a>",
                r#"<xsl:template match="b" priority="-1">low</xsl:template><xsl:template match="a/b">hi</xsl:template><xsl:template match="*">star<xsl:apply-templates/></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\nstarhi\n"
        );
    }

    #[test]
    fn namespaces() {
        let s = r#"<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:u="urn:u">"#;
        let t =
            |doc: &str, body: &str| run(doc, &format!("{s}{body}</xsl:stylesheet>"), &[]).unwrap();
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><r><s/></r><u:t/><xsl:if test="1"><q/></xsl:if></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r xmlns:u=\"urn:u\"><s/></r><u:t xmlns:u=\"urn:u\"/><q/>\n"
        );
        assert_eq!(
            t(
                r#"<p:a xmlns:p="urn:p" xmlns:q="urn:q"><p:b q:x="1"/><c xmlns="urn:d"/></p:a>"#,
                r#"<xsl:template match="/"><r><xsl:copy-of select="//p:b" xmlns:p="urn:p"/></r></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r xmlns:u=\"urn:u\"><p:b xmlns:p=\"urn:p\" xmlns:q=\"urn:q\" q:x=\"1\"/></r>\n"
        );
        assert_eq!(
            t(
                r#"<a xmlns="urn:d"><b/></a>"#,
                r#"<xsl:template match="/"><r xmlns="urn:x"><xsl:copy-of select="*/*"/><xsl:element name="n"/><xsl:element name="q:y" namespace="urn:q"/></r></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r xmlns=\"urn:x\" xmlns:u=\"urn:u\"><b xmlns=\"urn:d\"/><n/><q:y xmlns:q=\"urn:q\"/></r>\n"
        );
        assert_eq!(
            t(
                r#"<p:a xmlns:p="urn:p"><p:b>1</p:b></p:a>"#,
                r#"<xsl:template match="z:b" xmlns:z="urn:p">got<xsl:value-of select="."/></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\ngot1\n"
        );
    }

    #[test]
    fn errors() {
        let parse = "failed to parse stylesheet";
        let apply = "failed to apply stylesheet";
        assert_eq!(run("<a/>", "<x/>", &[]).unwrap_err(), parse);
        assert_eq!(t("<a/>", "<xsl:foo/>"), parse);
        assert_eq!(t("<a/>", "junk"), parse);
        assert_eq!(t("<a/>", "<foo/>"), parse);
        assert_eq!(t("<a/>", "<xsl:template><r/></xsl:template>"), parse);
        assert_eq!(t("<a/>", r#"<xsl:template match="1+2"/>"#), parse);
        assert_eq!(t("<a/>", r#"<xsl:template match="/["/>"#), parse);
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><r><xsl:value-of select="/["/></r></xsl:template>"#
            ),
            "failed to parse stylesheet: Invalid expression"
        );
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><r a="{1+}"/></xsl:template>"#
            ),
            "failed to parse stylesheet: Invalid expression"
        );
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><xsl:value-of select="foo(1)"/></xsl:template>"#
            ),
            "failed to apply stylesheet: Unregistered function"
        );
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><r><xsl:apply-templates select="1"/></r></xsl:template>"#
            ),
            apply
        );
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><r><s/><xsl:attribute name="late">v</xsl:attribute></r></xsl:template>"#
            ),
            apply
        );
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><xsl:message terminate="yes">x</xsl:message></xsl:template>"#
            ),
            apply
        );
        // infinite recursion stops at libxslt's depth limit or before the
        // stack overflows
        let size = 8 << 20;
        let r = std::thread::Builder::new()
            .stack_size(size)
            .spawn(move || {
                errors::stack::set_stack_base(size);
                t("<a/>", r#"<xsl:template match="/"><xsl:apply-templates select="a"/></xsl:template><xsl:template match="a"><xsl:apply-templates select="."/></xsl:template>"#)
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(r, apply);
        // unknown XSLT instructions are ignored
        assert_eq!(
            t(
                "<a/>",
                r#"<xsl:template match="/"><r><xsl:bogus/>x</r></xsl:template>"#
            ),
            "<?xml version=\"1.0\"?>\n<r>x</r>\n"
        );
        let ext = r#"<xsl:stylesheet version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:sax="http://icl.com/saxon" extension-element-prefixes="sax"><xsl:template match="//foo"><sax:output href="0wn3d.txt" method="text"><xsl:value-of select="'x'"/></sax:output></xsl:template>"#;
        assert_eq!(
            run(
                "<xml><foo>Hello</foo></xml>",
                &format!("{ext}</xsl:stylesheet>"),
                &[]
            )
            .unwrap_err(),
            apply
        );
        let fb = format!(
            "{ext}<xsl:template match=\"/\"><r><sax:x><xsl:fallback>fb</xsl:fallback></sax:x></r></xsl:template></xsl:stylesheet>"
        );
        assert_eq!(
            run("<a/>", &fb, &[]).unwrap(),
            "<?xml version=\"1.0\"?>\n<r>fb</r>\n"
        );
    }

    #[test]
    fn simplified_stylesheet() {
        assert_eq!(
            run(
                "<a><b>1</b></a>",
                r#"<r xsl:version="1.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:value-of select="a/b"/></r>"#,
                &[]
            )
            .unwrap(),
            "<?xml version=\"1.0\"?>\n<r>1</r>\n"
        );
    }
}
