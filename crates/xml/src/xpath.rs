//! XPath 1.0 over the crate's tree, evaluated the way libxml2 2.9's xpath.c
//! does (node-set order, the namespace axis, conversions, number
//! formatting), plus the pieces of xml.c's xpath_internal and XMLTABLE that
//! sit on libxml: the document parse with PG_XML_STRICTNESS_ALL and
//! xml_xmlnodetoxmltype's node serialization.

use crate::parser::{DiagKind, Parser, XML_NS, is_name_char, is_name_start};
use crate::tree::{Document, Escape, Kind, NodeId, Saver};
use errors::{PgError, Result, args, error, report, sqlstate};

/// A node of a node-set: a tree node, an attribute (element, index) or a
/// namespace node (element, index into [`XDoc::ns_axis`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum XNode {
    Node(NodeId),
    Attr(NodeId, usize),
    Ns(NodeId, usize),
}

/// An XPath result object.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Nodes(Vec<XNode>),
    Bool(bool),
    Num(f64),
    Str(String),
}

/// A parsed document ready for XPath: the tree plus each node's rank in
/// document order.
pub struct XDoc {
    pub doc: Document,
    rank: Vec<usize>,
    order: Vec<NodeId>,
}

/// The XPath error messages of libxml's xmlXPathErrorMessages.
type Fail = &'static str;
const EXPR_ERR: Fail = "Invalid expression";
pub(crate) const RECURSION_ERR: Fail = "Recursion limit exceeded";
const TYPE_ERR: Fail = "Invalid type";
const ARITY_ERR: Fail = "Invalid number of arguments";
type R<T> = std::result::Result<T, Fail>;

impl XDoc {
    pub fn new(doc: Document) -> XDoc {
        let mut order = Vec::with_capacity(doc.nodes.len());
        let mut stack = vec![0];
        while let Some(n) = stack.pop() {
            order.push(n);
            stack.extend(doc.nodes[n].children.iter().rev());
        }
        let mut rank = vec![usize::MAX; doc.nodes.len()];
        for (i, &n) in order.iter().enumerate() {
            rank[n] = i;
        }
        XDoc { doc, rank, order }
    }

    fn key(&self, n: XNode) -> (usize, u8, usize) {
        match n {
            XNode::Node(id) => (self.rank[id], 0, 0),
            XNode::Ns(e, k) => (self.rank[e], 1, k),
            XNode::Attr(e, i) => (self.rank[e], 2, i),
        }
    }

    fn sort(&self, v: &mut Vec<XNode>) {
        v.sort_by_key(|&n| self.key(n));
        v.dedup();
    }

    fn kind(&self, id: NodeId) -> &Kind {
        &self.doc.nodes[id].kind
    }

    fn element(&self, id: NodeId) -> Option<&crate::tree::Element> {
        match self.kind(id) {
            Kind::Element(e) => Some(e),
            _ => None,
        }
    }

    /// The namespace `prefix` stands for at element `id` (xmlSearchNs).
    pub(crate) fn lookup_ns(&self, id: NodeId, prefix: Option<&str>) -> Option<&str> {
        if prefix == Some("xml") {
            return Some(XML_NS);
        }
        let mut cur = Some(id);
        while let Some(n) = cur {
            if let Some(e) = self.element(n)
                && let Some((_, uri)) = e.ns.iter().find(|(p, _)| p.as_deref() == prefix)
            {
                return (!(prefix.is_none() && uri.is_empty())).then_some(uri.as_str());
            }
            cur = self.doc.nodes[n].parent;
        }
        None
    }

    /// An element's or attribute's namespace URI.
    fn ns_uri(&self, n: XNode) -> Option<&str> {
        match n {
            XNode::Node(id) => {
                let e = self.element(id)?;
                self.lookup_ns(id, e.prefix.as_deref())
            }
            XNode::Attr(e, i) => {
                let p = self.element(e)?.attrs[i].prefix.as_deref()?;
                self.lookup_ns(e, Some(p))
            }
            XNode::Ns(..) => None,
        }
    }

    /// xmlXPathNextNamespace's order: the XML namespace, then
    /// xmlGetNsList (innermost declarations first) backwards.
    pub fn ns_axis(&self, id: NodeId) -> Vec<(Option<String>, String)> {
        let mut list: Vec<(Option<String>, String)> = Vec::new();
        let mut cur = Some(id);
        while let Some(n) = cur {
            if let Some(e) = self.element(n) {
                for (p, u) in &e.ns {
                    if !list.iter().any(|(q, _)| q == p) {
                        list.push((p.clone(), u.clone()));
                    }
                }
            }
            cur = self.doc.nodes[n].parent;
        }
        list.reverse();
        list.insert(0, (Some("xml".into()), XML_NS.into()));
        list
    }

    fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.doc.nodes[id]
            .children
            .iter()
            .copied()
            .filter(|&c| !matches!(self.kind(c), Kind::DocType(_)))
    }

    fn descendants(&self, id: NodeId, out: &mut Vec<XNode>) {
        for c in self.children(id) {
            out.push(XNode::Node(c));
            self.descendants(c, out);
        }
    }

    /// The tree node an attribute or namespace node hangs off.
    fn base(n: XNode) -> NodeId {
        match n {
            XNode::Node(id) | XNode::Attr(id, _) | XNode::Ns(id, _) => id,
        }
    }

    pub(crate) fn parent(&self, n: XNode) -> Option<NodeId> {
        match n {
            XNode::Node(id) => self.doc.nodes[id].parent,
            XNode::Attr(e, _) | XNode::Ns(e, _) => Some(e),
        }
    }

    /// The last node (in document order) of `id`'s subtree.
    fn subtree_end(&self, id: NodeId) -> usize {
        let mut n = id;
        while let Some(&c) = self.doc.nodes[n].children.last() {
            n = c;
        }
        self.rank[n]
    }

    fn axis(&self, axis: Axis, n: XNode) -> Vec<XNode> {
        let mut out = Vec::new();
        let node = |id| XNode::Node(id);
        match axis {
            Axis::Child => {
                if let XNode::Node(id) = n {
                    out.extend(self.children(id).map(node));
                }
            }
            Axis::Descendant | Axis::DescendantOrSelf => {
                if axis == Axis::DescendantOrSelf {
                    out.push(n);
                }
                if let XNode::Node(id) = n {
                    self.descendants(id, &mut out);
                }
            }
            Axis::Parent => out.extend(self.parent(n).map(node)),
            Axis::Ancestor | Axis::AncestorOrSelf => {
                if axis == Axis::AncestorOrSelf {
                    out.push(n);
                }
                let mut cur = self.parent(n);
                while let Some(p) = cur {
                    out.push(node(p));
                    cur = self.doc.nodes[p].parent;
                }
            }
            Axis::FollowingSibling | Axis::PrecedingSibling => {
                if let XNode::Node(id) = n
                    && let Some(p) = self.doc.nodes[id].parent
                {
                    let sibs: Vec<NodeId> = self.children(p).collect();
                    if let Some(i) = sibs.iter().position(|&s| s == id) {
                        if axis == Axis::FollowingSibling {
                            out.extend(sibs[i + 1..].iter().copied().map(node));
                        } else {
                            out.extend(sibs[..i].iter().rev().copied().map(node));
                        }
                    }
                }
            }
            Axis::Following => {
                let b = Self::base(n);
                let end = self.subtree_end(b);
                out.extend(
                    self.order[end + 1..]
                        .iter()
                        .copied()
                        .filter(|&c| !matches!(self.kind(c), Kind::DocType(_)))
                        .map(node),
                );
            }
            Axis::Preceding => {
                let b = Self::base(n);
                let mut anc = Vec::new();
                let mut cur = Some(b);
                while let Some(p) = cur {
                    anc.push(p);
                    cur = self.doc.nodes[p].parent;
                }
                out.extend(
                    self.order[..self.rank[b]]
                        .iter()
                        .rev()
                        .copied()
                        .filter(|c| !anc.contains(c) && !matches!(self.kind(*c), Kind::DocType(_)))
                        .map(node),
                );
            }
            Axis::Attribute => {
                if let XNode::Node(id) = n
                    && let Some(e) = self.element(id)
                {
                    out.extend((0..e.attrs.len()).map(|i| XNode::Attr(id, i)));
                }
            }
            Axis::Namespace => {
                if let XNode::Node(id) = n
                    && self.element(id).is_some()
                {
                    out.extend((0..self.ns_axis(id).len()).map(|k| XNode::Ns(id, k)));
                }
            }
            Axis::Itself => out.push(n),
        }
        out
    }

    fn text_into(&self, id: NodeId, out: &mut String) {
        for &c in &self.doc.nodes[id].children {
            match self.kind(c) {
                Kind::Text(t) | Kind::CData(t) => out.push_str(t),
                Kind::Element(_) => self.text_into(c, out),
                _ => {}
            }
        }
    }

    /// The string-value of a node (xmlXPathCastNodeToString).
    pub fn node_string(&self, n: XNode) -> String {
        match n {
            XNode::Node(id) => match self.kind(id) {
                Kind::Document | Kind::Element(_) => {
                    let mut s = String::new();
                    self.text_into(id, &mut s);
                    s
                }
                Kind::Text(t) | Kind::CData(t) | Kind::Comment(t) => t.clone(),
                Kind::Pi { data, .. } => data.clone().unwrap_or_default(),
                Kind::EntityRef(_) | Kind::DocType(_) => String::new(),
            },
            XNode::Attr(e, i) => self
                .element(e)
                .map_or(String::new(), |el| el.attrs[i].value.clone()),
            XNode::Ns(e, k) => self.ns_axis(e).swap_remove(k).1,
        }
    }

    /// The local name, as local-name() gives it.
    fn local_name(&self, n: XNode) -> String {
        match n {
            XNode::Node(id) => match self.kind(id) {
                Kind::Element(e) => e.name.clone(),
                Kind::Pi { target, .. } => target.clone(),
                _ => String::new(),
            },
            XNode::Attr(e, i) => self
                .element(e)
                .map_or(String::new(), |el| el.attrs[i].name.clone()),
            XNode::Ns(e, k) => self.ns_axis(e).swap_remove(k).0.unwrap_or_default(),
        }
    }

    fn qname(&self, n: XNode) -> String {
        match n {
            XNode::Node(id) if let Some(e) = self.element(id) => e.qname(),
            XNode::Attr(e, i) => self.element(e).map_or(String::new(), |el| {
                crate::tree::qname(el.attrs[i].prefix.as_deref(), &el.attrs[i].name)
            }),
            _ => self.local_name(n),
        }
    }

    /// `xmlNodeDump(buf, doc, node, 1, 0)` of the node in place (contrib
    /// xml2): no namespace reconciliation, an attribute as ` name="value"`,
    /// the document node with its XML declaration, a namespace node as its
    /// URI (xml2 casts those to string).
    pub fn node_dump(&self, n: XNode) -> String {
        let doc = &self.doc;
        let mut s = Saver {
            doc,
            out: String::new(),
            format: false,
            level: 1,
            // no output encoding: attributes get non-ASCII as `&#x..;`
            esc: Escape {
                text_entities: false,
                attr_non_ascii: true,
            },
        };
        match n {
            XNode::Ns(..) => return self.node_string(n),
            XNode::Attr(e, i) => {
                let a = &self.element(e).expect("attribute of an element").attrs[i];
                s.out.push(' ');
                s.out
                    .push_str(&crate::tree::qname(a.prefix.as_deref(), &a.name));
                s.out.push_str("=\"");
                crate::tree::escape_attr(&mut s.out, &a.value, s.esc.attr_non_ascii);
                s.out.push('"');
            }
            XNode::Node(0) => {
                // xmlDocContentDumpOutput; xmlSAX2EndDocument gave the
                // document an encoding (UTF-8 when none was declared)
                s.out.push_str("<?xml version=");
                crate::tree::quoted(&mut s.out, doc.version.as_deref().unwrap_or("1.0"));
                s.out.push_str(" encoding=");
                crate::tree::quoted(&mut s.out, doc.encoding.as_deref().unwrap_or("UTF-8"));
                match doc.standalone {
                    0 => s.out.push_str(" standalone=\"no\""),
                    1 => s.out.push_str(" standalone=\"yes\""),
                    _ => {}
                }
                s.out.push_str("?>\n");
                for &c in &doc.nodes[0].children {
                    s.node(c, true);
                    s.out.push('\n');
                }
            }
            XNode::Node(id) => s.node(id, true),
        }
        s.out
    }

    /// xml.c xml_xmlnodetoxmltype: attributes, text and namespace nodes as
    /// their escaped string-value, anything else dumped (xmlCopyNode +
    /// xmlNodeDump, so an element carries the namespace declarations its
    /// subtree needs).
    pub fn node_xml(&self, n: XNode) -> String {
        let id = match n {
            XNode::Node(id) if !matches!(self.kind(id), Kind::Text(_)) => id,
            _ => return crate::escape_xml(&self.node_string(n)),
        };
        // xmlNodeDumpOutput saves as "UTF-8": text escaped by
        // xmlEscapeContent; attributes of a node without a document (the
        // copy) get non-ASCII as character references
        let esc = Escape {
            text_entities: false,
            attr_non_ascii: true,
        };
        if id == 0 {
            // xmlDocContentDumpOutput: the copied document takes the
            // encoding, so its attributes keep non-ASCII as is
            let doc = &self.doc;
            let mut s = Saver {
                doc,
                out: String::from("<?xml version="),
                format: false,
                level: 0,
                esc: Escape {
                    text_entities: false,
                    attr_non_ascii: false,
                },
            };
            crate::tree::quoted(&mut s.out, doc.version.as_deref().unwrap_or("1.0"));
            s.out.push_str(" encoding=\"UTF-8\"");
            match doc.standalone {
                0 => s.out.push_str(" standalone=\"no\""),
                1 => s.out.push_str(" standalone=\"yes\""),
                _ => {}
            }
            s.out.push_str("?>\n");
            for &c in &doc.nodes[0].children {
                s.node(c, true);
                s.out.push('\n');
            }
            return s.out;
        }
        let mut copy = Document::default();
        copy.graft(0, &self.doc, id);
        if self.element(id).is_some() {
            let mut extra = Vec::new();
            self.reconcile(id, id, &mut extra);
            let root = copy.nodes[0].children[0];
            if let Kind::Element(e) = &mut copy.nodes[root].kind {
                e.ns.extend(extra);
            }
        }
        let mut s = Saver {
            doc: &copy,
            out: String::new(),
            format: false,
            level: 0,
            esc,
        };
        s.node(copy.nodes[0].children[0], true);
        s.out
    }

    /// xmlStaticCopyNode's namespace handling: a prefix used in the copied
    /// subtree of `top` but declared outside it gets declared on the copy's
    /// root (`extra`, in the order libxml adds them).
    fn reconcile(&self, top: NodeId, id: NodeId, extra: &mut Vec<(Option<String>, String)>) {
        let Some(e) = self.element(id) else { return };
        let in_copy = |prefix: Option<&str>, extra: &Vec<(Option<String>, String)>| {
            if prefix == Some("xml") || extra.iter().any(|(p, _)| p.as_deref() == prefix) {
                return true;
            }
            let mut cur = id;
            loop {
                if let Some(el) = self.element(cur)
                    && el.ns.iter().any(|(p, _)| p.as_deref() == prefix)
                {
                    return true;
                }
                if cur == top {
                    return false;
                }
                cur = self.doc.nodes[cur].parent.expect("inside the subtree");
            }
        };
        let need = |prefix: Option<&str>, extra: &mut Vec<(Option<String>, String)>| {
            if !in_copy(prefix, extra)
                && let Some(uri) = self.lookup_ns(id, prefix)
            {
                extra.push((prefix.map(str::to_string), uri.to_string()));
            }
        };
        if self.lookup_ns(id, e.prefix.as_deref()).is_some() {
            need(e.prefix.as_deref(), extra);
        }
        for a in &e.attrs {
            if a.prefix.is_some() {
                need(a.prefix.as_deref(), extra);
            }
        }
        for &c in &self.doc.nodes[id].children {
            self.reconcile(top, c, extra);
        }
    }
}

/// xml.c xpath_internal's parse: the value as a document (any XML
/// declaration skipped), with namespace errors as errors
/// (PG_XML_STRICTNESS_ALL).
pub fn parse_xpath_input(data: &str, warnings: &mut Vec<PgError>) -> Result<XDoc> {
    let skip = super::parse_xml_decl(data).map_or(0, |d| d.len);
    parse_document(&data[skip..], warnings)
}

/// xmlCtxtReadMemory (options 0) under PG_XML_STRICTNESS_ALL, failing as
/// "could not parse XML document".
pub fn parse_document(data: &str, warnings: &mut Vec<PgError>) -> Result<XDoc> {
    let mut p = Parser::new(data.as_bytes(), true, false);
    p.parse_document();
    let mut buf = String::new();
    let mut occurred = false;
    for d in &p.diags {
        match d.kind {
            DiagKind::NotWellBalanced if occurred => continue,
            DiagKind::UndeclaredEntity => continue,
            DiagKind::Warning | DiagKind::NamespaceWarning => {
                warnings.push(report!(Warning, sqlstate::WARNING, "%s", &d.text));
            }
            DiagKind::Fatal | DiagKind::Error | DiagKind::NotWellBalanced | DiagKind::Namespace => {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&d.text);
                occurred = true;
            }
        }
    }
    if occurred || !p.well_formed {
        let e = error!(
            sqlstate::INVALID_XML_DOCUMENT,
            "could not parse XML document"
        );
        return Err(if buf.is_empty() {
            e
        } else {
            e.detail("%s", args![buf])
        });
    }
    Ok(XDoc::new(p.doc))
}

// ---- syntax ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Ancestor,
    AncestorOrSelf,
    Attribute,
    Child,
    Descendant,
    DescendantOrSelf,
    Following,
    FollowingSibling,
    Namespace,
    Parent,
    Preceding,
    PrecedingSibling,
    Itself,
}

fn axis_named(s: &str) -> Option<Axis> {
    Some(match s {
        "ancestor" => Axis::Ancestor,
        "ancestor-or-self" => Axis::AncestorOrSelf,
        "attribute" => Axis::Attribute,
        "child" => Axis::Child,
        "descendant" => Axis::Descendant,
        "descendant-or-self" => Axis::DescendantOrSelf,
        "following" => Axis::Following,
        "following-sibling" => Axis::FollowingSibling,
        "namespace" => Axis::Namespace,
        "parent" => Axis::Parent,
        "preceding" => Axis::Preceding,
        "preceding-sibling" => Axis::PrecedingSibling,
        "self" => Axis::Itself,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
enum Test {
    /// `*` or `p:*`
    Any(Option<String>),
    Name(Option<String>, String),
    Node,
    Text,
    Comment,
    Pi(Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
struct Step {
    axis: Axis,
    test: Test,
    preds: Vec<Ex>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Clone, Debug, PartialEq)]
enum Ex {
    Or(Box<Ex>, Box<Ex>),
    And(Box<Ex>, Box<Ex>),
    Cmp(Cmp, Box<Ex>, Box<Ex>),
    Arith(Arith, Box<Ex>, Box<Ex>),
    Neg(Box<Ex>),
    Union(Box<Ex>, Box<Ex>),
    Lit(String),
    Num(f64),
    /// `$name` (the QName as written).
    Var(String),
    Func(Option<String>, String, Vec<Ex>),
    Filter(Box<Ex>, Vec<Ex>),
    /// A location path from the root, from `base`'s nodes, or from the
    /// context node.
    Path {
        abs: bool,
        base: Option<Box<Ex>>,
        steps: Vec<Step>,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    LParen,
    RParen,
    LBrack,
    RBrack,
    Dot,
    DotDot,
    At,
    Comma,
    ColonColon,
    Slash,
    DSlash,
    Pipe,
    Plus,
    Minus,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// `*` as the multiply operator
    Mul,
    And,
    Or,
    Mod,
    Div,
    /// `*` as a name test
    Star,
    PrefixStar(String),
    QName(Option<String>, String),
    Lit(String),
    Num(f64),
    Var(String),
}

fn ncname_at(s: &[char], i: usize) -> usize {
    let mut j = i;
    if j < s.len() && s[j] != ':' && is_name_start(s[j] as u32) {
        j += 1;
        while j < s.len() && s[j] != ':' && is_name_char(s[j] as u32) {
            j += 1;
        }
    }
    j
}

fn lex(src: &str) -> R<Vec<Tok>> {
    let s: Vec<char> = src.chars().collect();
    let mut out: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if matches!(c, ' ' | '\t' | '\r' | '\n') {
            i += 1;
            continue;
        }
        // XPath 1.0 3.7: after a token that can end an operand, `*` and
        // an NCName are operators
        let operand_before = out.last().is_some_and(|t| {
            !matches!(
                t,
                Tok::At
                    | Tok::ColonColon
                    | Tok::LParen
                    | Tok::LBrack
                    | Tok::Comma
                    | Tok::And
                    | Tok::Or
                    | Tok::Mod
                    | Tok::Div
                    | Tok::Mul
                    | Tok::Slash
                    | Tok::DSlash
                    | Tok::Pipe
                    | Tok::Plus
                    | Tok::Minus
                    | Tok::Eq
                    | Tok::Ne
                    | Tok::Lt
                    | Tok::Le
                    | Tok::Gt
                    | Tok::Ge
            )
        });
        let next = s.get(i + 1).copied();
        let (tok, len) = match c {
            '(' => (Tok::LParen, 1),
            ')' => (Tok::RParen, 1),
            '[' => (Tok::LBrack, 1),
            ']' => (Tok::RBrack, 1),
            '@' => (Tok::At, 1),
            ',' => (Tok::Comma, 1),
            '|' => (Tok::Pipe, 1),
            '+' => (Tok::Plus, 1),
            '-' => (Tok::Minus, 1),
            '=' => (Tok::Eq, 1),
            '!' if next == Some('=') => (Tok::Ne, 2),
            '<' if next == Some('=') => (Tok::Le, 2),
            '<' => (Tok::Lt, 1),
            '>' if next == Some('=') => (Tok::Ge, 2),
            '>' => (Tok::Gt, 1),
            ':' if next == Some(':') => (Tok::ColonColon, 2),
            '/' if next == Some('/') => (Tok::DSlash, 2),
            '/' => (Tok::Slash, 1),
            '*' if operand_before => (Tok::Mul, 1),
            '*' => (Tok::Star, 1),
            '.' if next == Some('.') => (Tok::DotDot, 2),
            '.' if !next.is_some_and(|n| n.is_ascii_digit()) => (Tok::Dot, 1),
            '"' | '\'' => {
                let Some(end) = s[i + 1..].iter().position(|&q| q == c) else {
                    return Err("Unfinished literal");
                };
                let lit: String = s[i + 1..i + 1 + end].iter().collect();
                (Tok::Lit(lit), end + 2)
            }
            '0'..='9' | '.' => {
                let mut j = i;
                while j < s.len() && s[j].is_ascii_digit() {
                    j += 1;
                }
                if j < s.len() && s[j] == '.' {
                    j += 1;
                    while j < s.len() && s[j].is_ascii_digit() {
                        j += 1;
                    }
                }
                // libxml's xmlXPathCompNumber takes an exponent too
                if j < s.len() && (s[j] == 'e' || s[j] == 'E') {
                    let mut k = j + 1;
                    if k < s.len() && (s[k] == '+' || s[k] == '-') {
                        k += 1;
                    }
                    if k < s.len() && s[k].is_ascii_digit() {
                        while k < s.len() && s[k].is_ascii_digit() {
                            k += 1;
                        }
                        j = k;
                    }
                }
                let text: String = s[i..j].iter().collect();
                let v = if text == "." {
                    0.0
                } else {
                    text.parse::<f64>().map_err(|_| "Number encoding")?
                };
                (Tok::Num(v), j - i)
            }
            '$' => {
                let j = ncname_at(&s, i + 1);
                if j == i + 1 {
                    return Err("Expected $ for variable reference");
                }
                let mut k = j;
                if k < s.len() && s[k] == ':' && ncname_at(&s, k + 1) > k + 1 {
                    k = ncname_at(&s, k + 1);
                }
                (Tok::Var(s[i + 1..k].iter().collect()), k - i)
            }
            _ => {
                let j = ncname_at(&s, i);
                if j == i {
                    return Err(EXPR_ERR);
                }
                let name: String = s[i..j].iter().collect();
                if operand_before {
                    let t = match name.as_str() {
                        "and" => Tok::And,
                        "or" => Tok::Or,
                        "mod" => Tok::Mod,
                        "div" => Tok::Div,
                        _ => return Err(EXPR_ERR),
                    };
                    (t, j - i)
                } else if j < s.len() && s[j] == ':' && s.get(j + 1) == Some(&'*') {
                    (Tok::PrefixStar(name), j + 2 - i)
                } else if j < s.len() && s[j] == ':' && s.get(j + 1) != Some(&':') {
                    let k = ncname_at(&s, j + 1);
                    if k == j + 1 {
                        return Err(EXPR_ERR);
                    }
                    let local: String = s[j + 1..k].iter().collect();
                    (Tok::QName(Some(name), local), k - i)
                } else {
                    (Tok::QName(None, name), j - i)
                }
            }
        };
        out.push(tok);
        i += len;
    }
    Ok(out)
}

struct P {
    toks: Vec<Tok>,
    i: usize,
    /// sub-expressions and operators so far: bounds the depth of the tree
    /// (libxml: XPATH_MAX_RECURSION_DEPTH)
    ops: usize,
}

const MAX_OPS: usize = 5000;

const NODE_TYPES: [&str; 4] = ["comment", "text", "processing-instruction", "node"];

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i)
    }
    fn peek_at(&self, n: usize) -> Option<&Tok> {
        self.toks.get(self.i + n)
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == Some(t) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: &Tok) -> R<()> {
        if self.eat(t) { Ok(()) } else { Err(EXPR_ERR) }
    }

    /// Refuse expressions nested or chained deeper than libxml allows, and
    /// those that would overflow the stack.
    fn tick(&mut self) -> R<()> {
        self.ops += 1;
        if self.ops > MAX_OPS || errors::stack::stack_is_too_deep() {
            return Err(RECURSION_ERR);
        }
        Ok(())
    }

    fn expr(&mut self) -> R<Ex> {
        self.tick()?;
        let mut l = self.and()?;
        while self.eat(&Tok::Or) {
            self.tick()?;
            l = Ex::Or(Box::new(l), Box::new(self.and()?));
        }
        Ok(l)
    }
    fn and(&mut self) -> R<Ex> {
        let mut l = self.equality()?;
        while self.eat(&Tok::And) {
            self.tick()?;
            l = Ex::And(Box::new(l), Box::new(self.equality()?));
        }
        Ok(l)
    }
    fn equality(&mut self) -> R<Ex> {
        let mut l = self.relational()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Eq) => Cmp::Eq,
                Some(Tok::Ne) => Cmp::Ne,
                _ => return Ok(l),
            };
            self.i += 1;
            self.tick()?;
            l = Ex::Cmp(op, Box::new(l), Box::new(self.relational()?));
        }
    }
    fn relational(&mut self) -> R<Ex> {
        let mut l = self.additive()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Lt) => Cmp::Lt,
                Some(Tok::Le) => Cmp::Le,
                Some(Tok::Gt) => Cmp::Gt,
                Some(Tok::Ge) => Cmp::Ge,
                _ => return Ok(l),
            };
            self.i += 1;
            self.tick()?;
            l = Ex::Cmp(op, Box::new(l), Box::new(self.additive()?));
        }
    }
    fn additive(&mut self) -> R<Ex> {
        let mut l = self.multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Plus) => Arith::Add,
                Some(Tok::Minus) => Arith::Sub,
                _ => return Ok(l),
            };
            self.i += 1;
            self.tick()?;
            l = Ex::Arith(op, Box::new(l), Box::new(self.multiplicative()?));
        }
    }
    fn multiplicative(&mut self) -> R<Ex> {
        let mut l = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Mul) => Arith::Mul,
                Some(Tok::Div) => Arith::Div,
                Some(Tok::Mod) => Arith::Mod,
                _ => return Ok(l),
            };
            self.i += 1;
            self.tick()?;
            l = Ex::Arith(op, Box::new(l), Box::new(self.unary()?));
        }
    }
    fn unary(&mut self) -> R<Ex> {
        if self.eat(&Tok::Minus) {
            self.tick()?;
            return Ok(Ex::Neg(Box::new(self.unary()?)));
        }
        let mut l = self.path()?;
        while self.eat(&Tok::Pipe) {
            self.tick()?;
            l = Ex::Union(Box::new(l), Box::new(self.path()?));
        }
        Ok(l)
    }

    fn starts_step(&self) -> bool {
        match self.peek() {
            Some(Tok::Dot | Tok::DotDot | Tok::At | Tok::Star | Tok::PrefixStar(_)) => true,
            Some(Tok::QName(p, n)) => {
                self.peek_at(1) != Some(&Tok::LParen)
                    || (p.is_none() && NODE_TYPES.contains(&n.as_str()))
            }
            _ => false,
        }
    }

    fn path(&mut self) -> R<Ex> {
        match self.peek() {
            Some(Tok::Slash) => {
                self.i += 1;
                let steps = if self.starts_step() {
                    self.steps()?
                } else {
                    Vec::new()
                };
                Ok(Ex::Path {
                    abs: true,
                    base: None,
                    steps,
                })
            }
            Some(Tok::DSlash) => {
                self.i += 1;
                let mut steps = vec![descendant_or_self()];
                steps.extend(self.steps()?);
                Ok(Ex::Path {
                    abs: true,
                    base: None,
                    steps,
                })
            }
            Some(Tok::LParen | Tok::Lit(_) | Tok::Num(_) | Tok::Var(_)) => self.filter_path(),
            Some(Tok::QName(..)) if !self.starts_step() => self.filter_path(),
            _ => Ok(Ex::Path {
                abs: false,
                base: None,
                steps: self.steps()?,
            }),
        }
    }

    fn filter_path(&mut self) -> R<Ex> {
        let prim = self.primary()?;
        let mut preds = Vec::new();
        while self.peek() == Some(&Tok::LBrack) {
            preds.push(self.predicate()?);
        }
        let f = if preds.is_empty() {
            prim
        } else {
            Ex::Filter(Box::new(prim), preds)
        };
        let mut steps = Vec::new();
        match self.peek() {
            Some(Tok::Slash) => {
                self.i += 1;
            }
            Some(Tok::DSlash) => {
                self.i += 1;
                steps.push(descendant_or_self());
            }
            _ => return Ok(f),
        }
        steps.extend(self.steps()?);
        Ok(Ex::Path {
            abs: false,
            base: Some(Box::new(f)),
            steps,
        })
    }

    fn primary(&mut self) -> R<Ex> {
        let t = self.peek().cloned().ok_or(EXPR_ERR)?;
        self.i += 1;
        match t {
            Tok::LParen => {
                let e = self.expr()?;
                self.expect(&Tok::RParen)?;
                Ok(e)
            }
            Tok::Lit(s) => Ok(Ex::Lit(s)),
            Tok::Num(n) => Ok(Ex::Num(n)),
            Tok::Var(v) => Ok(Ex::Var(v)),
            Tok::QName(p, n) => {
                self.expect(&Tok::LParen)?;
                let mut args = Vec::new();
                if !self.eat(&Tok::RParen) {
                    loop {
                        args.push(self.expr()?);
                        if self.eat(&Tok::RParen) {
                            break;
                        }
                        self.expect(&Tok::Comma)?;
                    }
                }
                Ok(Ex::Func(p, n, args))
            }
            _ => Err(EXPR_ERR),
        }
    }

    fn predicate(&mut self) -> R<Ex> {
        self.expect(&Tok::LBrack)?;
        let e = self.expr()?;
        if !self.eat(&Tok::RBrack) {
            return Err("Invalid predicate");
        }
        Ok(e)
    }

    fn steps(&mut self) -> R<Vec<Step>> {
        let mut v = vec![self.step()?];
        loop {
            match self.peek() {
                Some(Tok::Slash) => {
                    self.i += 1;
                }
                Some(Tok::DSlash) => {
                    self.i += 1;
                    v.push(descendant_or_self());
                }
                _ => return Ok(v),
            }
            v.push(self.step()?);
        }
    }

    fn step(&mut self) -> R<Step> {
        if self.eat(&Tok::Dot) {
            return Ok(Step {
                axis: Axis::Itself,
                test: Test::Node,
                preds: Vec::new(),
            });
        }
        if self.eat(&Tok::DotDot) {
            return Ok(Step {
                axis: Axis::Parent,
                test: Test::Node,
                preds: Vec::new(),
            });
        }
        let mut axis = Axis::Child;
        if self.eat(&Tok::At) {
            axis = Axis::Attribute;
        } else if let Some(Tok::QName(None, n)) = self.peek()
            && self.peek_at(1) == Some(&Tok::ColonColon)
        {
            axis = axis_named(n).ok_or(EXPR_ERR)?;
            self.i += 2;
        }
        let t = self.peek().cloned().ok_or(EXPR_ERR)?;
        self.i += 1;
        let test = match t {
            Tok::Star => Test::Any(None),
            Tok::PrefixStar(p) => Test::Any(Some(p)),
            Tok::QName(None, n)
                if self.peek() == Some(&Tok::LParen) && NODE_TYPES.contains(&n.as_str()) =>
            {
                self.i += 1;
                let test = match n.as_str() {
                    "comment" => Test::Comment,
                    "text" => Test::Text,
                    "node" => Test::Node,
                    _ => match self.peek().cloned() {
                        Some(Tok::Lit(l)) => {
                            self.i += 1;
                            Test::Pi(Some(l))
                        }
                        _ => Test::Pi(None),
                    },
                };
                self.expect(&Tok::RParen)?;
                test
            }
            Tok::QName(p, n) => Test::Name(p, n),
            _ => return Err(EXPR_ERR),
        };
        let mut preds = Vec::new();
        while self.peek() == Some(&Tok::LBrack) {
            preds.push(self.predicate()?);
        }
        Ok(Step { axis, test, preds })
    }
}

fn descendant_or_self() -> Step {
    Step {
        axis: Axis::DescendantOrSelf,
        test: Test::Node,
        preds: Vec::new(),
    }
}

/// A compiled XPath expression.
#[derive(Clone, Debug)]
pub struct XPath(Ex);

/// xmlXPathCtxtCompile: errors as xml.c reports them ("invalid XPath
/// expression" with libxml's message as the detail).
pub fn compile(src: &str) -> Result<XPath> {
    compile_msg(src).map_err(|m| {
        error!(
            sqlstate::INVALID_ARGUMENT_FOR_XQUERY,
            "invalid XPath expression"
        )
        .detail("%s", args![m])
    })
}

/// xmlXPathCtxtCompile, failing with libxml's message.
pub(crate) fn compile_msg(src: &str) -> R<XPath> {
    let toks = lex(src)?;
    let mut p = P { toks, i: 0, ops: 0 };
    let e = p.expr()?;
    if p.i != p.toks.len() {
        return Err(EXPR_ERR);
    }
    Ok(XPath(e))
}

// ---- XSLT patterns ----

/// One alternative of an XSLT pattern: a location path of child and
/// attribute steps (`//` as a descendant-or-self::node() step).
#[derive(Clone, Debug)]
pub(crate) struct Pattern {
    abs: bool,
    steps: Vec<Step>,
}

impl XPath {
    /// The expression as XSLT pattern alternatives with their default
    /// priorities (XSLT 1.0 5.5); `None` when it is not a pattern.
    pub(crate) fn patterns(&self) -> Option<Vec<(Pattern, f64)>> {
        fn split(e: &Ex, out: &mut Vec<(Pattern, f64)>) -> Option<()> {
            match e {
                Ex::Union(a, b) => {
                    split(a, out)?;
                    split(b, out)
                }
                Ex::Path {
                    abs,
                    base: None,
                    steps,
                } => {
                    let dos = descendant_or_self();
                    for (i, st) in steps.iter().enumerate() {
                        let ok = matches!(st.axis, Axis::Child | Axis::Attribute)
                            || (*st == dos && i + 1 < steps.len());
                        if !ok {
                            return None;
                        }
                    }
                    let prio = match &steps[..] {
                        [st] if !abs && st.preds.is_empty() => match &st.test {
                            Test::Name(..) | Test::Pi(Some(_)) => 0.0,
                            Test::Any(Some(_)) => -0.25,
                            _ => -0.5,
                        },
                        _ => 0.5,
                    };
                    out.push((
                        Pattern {
                            abs: *abs,
                            steps: steps.clone(),
                        },
                        prio,
                    ));
                    Some(())
                }
                _ => None,
            }
        }
        let mut out = Vec::new();
        split(&self.0, &mut out)?;
        Some(out)
    }

    /// The variable name when the expression is just `$name`.
    pub(crate) fn var_name(&self) -> Option<&str> {
        match &self.0 {
            Ex::Var(v) => Some(v),
            _ => None,
        }
    }

    /// Evaluation for XSLT: context position and size, variables and
    /// current(); errors as libxml's message.
    pub(crate) fn eval_env(
        &self,
        d: &XDoc,
        ns: &[(String, String)],
        c: (XNode, usize, usize),
        env: &Env,
    ) -> R<Value> {
        let ev = Ev {
            d,
            ns,
            env: Some(env),
        };
        ev.eval(
            &self.0,
            Cx {
                node: c.0,
                pos: c.1,
                size: c.2,
            },
        )
    }
}

impl Pattern {
    /// Whether `n` matches: walk the steps backwards from `n` up its
    /// ancestors (libxslt's xsltTestCompMatch).
    pub(crate) fn matches(
        &self,
        d: &XDoc,
        ns: &[(String, String)],
        env: &Env,
        n: XNode,
    ) -> R<bool> {
        let ev = Ev {
            d,
            ns,
            env: Some(env),
        };
        ev.match_steps(self.abs, &self.steps, n)
    }
}

/// What XSLT adds to an XPath evaluation.
pub(crate) struct Env<'a> {
    /// A variable's value by QName.
    pub vars: &'a dyn Fn(&str) -> Option<Value>,
    /// current().
    pub current: XNode,
}

/// xmlXPathCastToString of a result.
pub(crate) fn value_string(d: &XDoc, v: &Value) -> String {
    let ev = Ev {
        d,
        ns: &[],
        env: None,
    };
    ev.to_str(v)
}

/// xmlXPathCastToBoolean.
pub(crate) fn value_bool(v: &Value) -> bool {
    match v {
        Value::Nodes(n) => !n.is_empty(),
        Value::Bool(b) => *b,
        Value::Num(n) => *n != 0.0 && !n.is_nan(),
        Value::Str(s) => !s.is_empty(),
    }
}

// ---- evaluation ----

#[derive(Clone, Copy)]
struct Cx {
    node: XNode,
    pos: usize,
    size: usize,
}

struct Ev<'a> {
    d: &'a XDoc,
    ns: &'a [(String, String)],
    env: Option<&'a Env<'a>>,
}

impl XPath {
    /// xmlXPathCompiledEval with context node `node` and the registered
    /// namespaces `ns` (prefix, URI); errors as "could not create XPath
    /// object".
    pub fn eval(&self, d: &XDoc, ns: &[(String, String)], node: XNode) -> Result<Value> {
        let ev = Ev { d, ns, env: None };
        ev.eval(
            &self.0,
            Cx {
                node,
                pos: 1,
                size: 1,
            },
        )
        .map_err(|m| {
            error!(
                sqlstate::INVALID_ARGUMENT_FOR_XQUERY,
                "could not create XPath object"
            )
            .detail("%s", args![m])
        })
    }
}

/// xmlXPathStringEvalNumber.
pub fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches([' ', '\t', '\r', '\n']);
    let b = t.as_bytes();
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let digits = |i: &mut usize| {
        let st = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > st
    };
    let int = digits(&mut i);
    let mut frac = false;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        frac = digits(&mut i);
    }
    if !int && !frac {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if digits(&mut j) {
            i = j;
        }
    }
    if i != b.len() {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// xmlXPathFormatNumber (xmlXPathCastNumberToString).
pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n > i32::MIN as f64 && n < i32::MAX as f64 && n == (n as i32) as f64 {
        return (n as i32).to_string();
    }
    let a = n.abs();
    let mut work = if !(1e-5..=1e9).contains(&a) {
        // "%*.*e" with DBL_DIG - 1 fraction digits, trailing zeros of the
        // mantissa dropped
        let s = format!("{n:.14e}");
        let (m, e) = s.split_once('e').expect("exponent");
        let ev: i32 = e.parse().expect("exponent");
        let m = m.trim_end_matches('0').trim_end_matches('.');
        return format!("{m}e{}{:02}", if ev < 0 { '-' } else { '+' }, ev.abs());
    } else {
        let ip = a.log10() as i32;
        let fp = if ip > 0 { 15 - ip - 1 } else { 15 - ip };
        format!("{n:.*}", fp.max(0) as usize)
    };
    if work.contains('.') {
        while work.ends_with('0') {
            work.pop();
        }
        if work.ends_with('.') {
            work.pop();
        }
    }
    work
}

fn fmod(a: f64, b: f64) -> f64 {
    a % b
}

impl Ev<'_> {
    fn to_bool(&self, v: &Value) -> bool {
        value_bool(v)
    }

    /// Pattern matching: `n` against `steps` (the last step first).
    fn match_steps(&self, abs: bool, steps: &[Step], n: XNode) -> R<bool> {
        let Some((st, rest)) = steps.split_last() else {
            return Ok(!abs || n == XNode::Node(0));
        };
        if *st == descendant_or_self() {
            // some ancestor-or-self of n matches the rest
            let mut cur = Some(n);
            while let Some(m) = cur {
                if self.match_steps(abs, rest, m)? {
                    return Ok(true);
                }
                cur = self.d.parent(m).map(XNode::Node);
            }
            return Ok(false);
        }
        let fits = match (st.axis, n) {
            (Axis::Attribute, XNode::Attr(..)) => true,
            (Axis::Child, XNode::Node(id)) => id != 0,
            _ => false,
        };
        let Some(parent) = self.d.parent(n) else {
            return Ok(false);
        };
        if !fits {
            return Ok(false);
        }
        let ok = if st.preds.is_empty() {
            let uri = match &st.test {
                Test::Any(Some(p)) | Test::Name(Some(p), _) => Some(self.resolve(p)?),
                _ => None,
            };
            self.test(st, n, uri.as_deref())
        } else {
            self.step(st, &[XNode::Node(parent)])?.contains(&n)
        };
        Ok(ok && self.match_steps(abs, rest, XNode::Node(parent))?)
    }
    fn to_str(&self, v: &Value) -> String {
        match v {
            Value::Nodes(n) => n.first().map_or(String::new(), |&f| self.d.node_string(f)),
            Value::Bool(b) => if *b { "true" } else { "false" }.into(),
            Value::Num(n) => number_to_string(*n),
            Value::Str(s) => s.clone(),
        }
    }
    fn to_num(&self, v: &Value) -> f64 {
        match v {
            Value::Bool(b) => f64::from(u8::from(*b)),
            Value::Num(n) => *n,
            _ => string_to_number(&self.to_str(v)),
        }
    }

    fn nodes(&self, v: Value) -> R<Vec<XNode>> {
        match v {
            Value::Nodes(n) => Ok(n),
            _ => Err(TYPE_ERR),
        }
    }

    fn eval(&self, e: &Ex, c: Cx) -> R<Value> {
        if errors::stack::stack_is_too_deep() {
            return Err(RECURSION_ERR);
        }
        Ok(match e {
            Ex::Or(a, b) => {
                Value::Bool(self.to_bool(&self.eval(a, c)?) || self.to_bool(&self.eval(b, c)?))
            }
            Ex::And(a, b) => {
                Value::Bool(self.to_bool(&self.eval(a, c)?) && self.to_bool(&self.eval(b, c)?))
            }
            Ex::Cmp(op, a, b) => {
                let (x, y) = (self.eval(a, c)?, self.eval(b, c)?);
                Value::Bool(self.compare(*op, &x, &y))
            }
            Ex::Arith(op, a, b) => {
                let x = self.to_num(&self.eval(a, c)?);
                let y = self.to_num(&self.eval(b, c)?);
                Value::Num(match op {
                    Arith::Add => x + y,
                    Arith::Sub => x - y,
                    Arith::Mul => x * y,
                    Arith::Div => x / y,
                    Arith::Mod => fmod(x, y),
                })
            }
            Ex::Neg(a) => Value::Num(-self.to_num(&self.eval(a, c)?)),
            Ex::Union(a, b) => {
                let mut x = self.nodes(self.eval(a, c)?)?;
                x.extend(self.nodes(self.eval(b, c)?)?);
                self.d.sort(&mut x);
                Value::Nodes(x)
            }
            Ex::Lit(s) => Value::Str(s.clone()),
            Ex::Num(n) => Value::Num(*n),
            Ex::Var(name) => {
                return self
                    .env
                    .and_then(|env| (env.vars)(name))
                    .ok_or("Undefined variable");
            }
            Ex::Func(p, name, args) => {
                if p.is_some() {
                    return Err("Unregistered function");
                }
                self.call(name, args, c)?
            }
            Ex::Filter(prim, preds) => {
                let mut set = self.nodes(self.eval(prim, c)?)?;
                for p in preds {
                    set = self.filter(set, p)?;
                }
                Value::Nodes(set)
            }
            Ex::Path { abs, base, steps } => {
                let mut set = if *abs {
                    vec![XNode::Node(0)]
                } else if let Some(b) = base {
                    self.nodes(self.eval(b, c)?)?
                } else {
                    vec![c.node]
                };
                for st in steps {
                    set = self.step(st, &set)?;
                }
                Value::Nodes(set)
            }
        })
    }

    fn filter(&self, set: Vec<XNode>, pred: &Ex) -> R<Vec<XNode>> {
        let size = set.len();
        let mut out = Vec::new();
        for (i, n) in set.into_iter().enumerate() {
            let v = self.eval(
                pred,
                Cx {
                    node: n,
                    pos: i + 1,
                    size,
                },
            )?;
            let keep = match v {
                Value::Num(x) => x == (i + 1) as f64,
                v => self.to_bool(&v),
            };
            if keep {
                out.push(n);
            }
        }
        Ok(out)
    }

    fn resolve(&self, prefix: &str) -> R<String> {
        if prefix == "xml" {
            return Ok(XML_NS.into());
        }
        self.ns
            .iter()
            .rev()
            .find(|(p, _)| p == prefix)
            .map(|(_, u)| u.clone())
            .ok_or("Undefined namespace prefix")
    }

    fn step(&self, st: &Step, input: &[XNode]) -> R<Vec<XNode>> {
        let uri = match &st.test {
            Test::Any(Some(p)) | Test::Name(Some(p), _) => Some(self.resolve(p)?),
            _ => None,
        };
        let mut out = Vec::new();
        for &n in input {
            let mut cand: Vec<XNode> = (self.d.axis(st.axis, n).into_iter())
                .filter(|&m| self.test(st, m, uri.as_deref()))
                .collect();
            for p in &st.preds {
                cand = self.filter(cand, p)?;
            }
            out.extend(cand);
        }
        self.d.sort(&mut out);
        Ok(out)
    }

    fn test(&self, st: &Step, n: XNode, uri: Option<&str>) -> bool {
        let d = self.d;
        let principal = |n: XNode| match st.axis {
            Axis::Attribute => matches!(n, XNode::Attr(..)),
            Axis::Namespace => matches!(n, XNode::Ns(..)),
            _ => matches!(n, XNode::Node(id) if d.element(id).is_some()),
        };
        let kind = |n: XNode| match n {
            XNode::Node(id) => Some(d.kind(id)),
            _ => None,
        };
        match &st.test {
            Test::Node => true,
            Test::Text => matches!(kind(n), Some(Kind::Text(_) | Kind::CData(_))),
            Test::Comment => matches!(kind(n), Some(Kind::Comment(_))),
            Test::Pi(t) => match kind(n) {
                Some(Kind::Pi { target, .. }) => t.as_ref().is_none_or(|t| t == target),
                _ => false,
            },
            Test::Any(None) => principal(n),
            Test::Any(Some(_)) => principal(n) && !matches!(n, XNode::Ns(..)) && d.ns_uri(n) == uri,
            Test::Name(p, local) => {
                if !principal(n) {
                    return false;
                }
                match n {
                    XNode::Ns(e, k) => {
                        p.is_none() && d.ns_axis(e)[k].0.as_deref() == Some(local.as_str())
                    }
                    _ => d.local_name(n) == *local && d.ns_uri(n) == uri,
                }
            }
        }
    }

    fn compare(&self, op: Cmp, x: &Value, y: &Value) -> bool {
        use Value::*;
        let num_cmp = |a: f64, b: f64| match op {
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
            Cmp::Lt => a < b,
            Cmp::Le => a <= b,
            Cmp::Gt => a > b,
            Cmp::Ge => a >= b,
        };
        let eq = matches!(op, Cmp::Eq | Cmp::Ne);
        let strs =
            |n: &Vec<XNode>| -> Vec<String> { n.iter().map(|&m| self.d.node_string(m)).collect() };
        match (x, y) {
            (Nodes(a), Nodes(b)) => {
                let (sa, sb) = (strs(a), strs(b));
                sa.iter().any(|p| {
                    sb.iter().any(|q| {
                        if eq {
                            (p == q) == (op == Cmp::Eq)
                        } else {
                            num_cmp(string_to_number(p), string_to_number(q))
                        }
                    })
                })
            }
            (Nodes(a), other) | (other, Nodes(a)) => {
                let flipped = !matches!(x, Nodes(_));
                let side = |p: Value, q: Value| {
                    if flipped {
                        self.compare(op, &q, &p)
                    } else {
                        self.compare(op, &p, &q)
                    }
                };
                match other {
                    Bool(_) => side(Bool(!a.is_empty()), other.clone()),
                    Num(_) => strs(a)
                        .into_iter()
                        .any(|s| side(Num(string_to_number(&s)), other.clone())),
                    Str(_) => strs(a).into_iter().any(|s| side(Str(s), other.clone())),
                    Nodes(_) => unreachable!(),
                }
            }
            _ if eq => {
                let r = if matches!(x, Bool(_)) || matches!(y, Bool(_)) {
                    self.to_bool(x) == self.to_bool(y)
                } else if matches!(x, Num(_)) || matches!(y, Num(_)) {
                    self.to_num(x) == self.to_num(y)
                } else {
                    self.to_str(x) == self.to_str(y)
                };
                r == (op == Cmp::Eq)
            }
            _ => num_cmp(self.to_num(x), self.to_num(y)),
        }
    }

    fn call(&self, name: &str, args: &[Ex], c: Cx) -> R<Value> {
        let n = args.len();
        let arity = |ok: bool| if ok { Ok(()) } else { Err(ARITY_ERR) };
        let arg = |i: usize| self.eval(&args[i], c);
        let str_arg = |i: usize| -> R<String> {
            if i < n {
                Ok(self.to_str(&arg(i)?))
            } else {
                Ok(self.d.node_string(c.node))
            }
        };
        // the node-set argument of the name functions (the context node
        // when absent); None: empty
        let node_arg = || -> R<Option<XNode>> {
            if n == 0 {
                return Ok(Some(c.node));
            }
            Ok(self.nodes(arg(0)?)?.first().copied())
        };
        Ok(match name {
            "current" if let Some(env) = self.env => {
                arity(n == 0)?;
                Value::Nodes(vec![env.current])
            }
            "last" => {
                arity(n == 0)?;
                Value::Num(c.size as f64)
            }
            "position" => {
                arity(n == 0)?;
                Value::Num(c.pos as f64)
            }
            "count" => {
                arity(n == 1)?;
                Value::Num(self.nodes(arg(0)?)?.len() as f64)
            }
            "id" => {
                arity(n == 1)?;
                let ids: Vec<String> = match arg(0)? {
                    Value::Nodes(ns) => ns.iter().map(|&m| self.d.node_string(m)).collect(),
                    v => vec![self.to_str(&v)],
                };
                let want: Vec<&str> = ids
                    .iter()
                    .flat_map(|s| s.split_ascii_whitespace())
                    .collect();
                let mut out = Vec::new();
                for &id in &self.d.order {
                    if let Some(e) = self.d.element(id)
                        && e.attrs.iter().any(|a| {
                            a.prefix.as_deref() == Some("xml")
                                && a.name == "id"
                                && want.contains(&a.value.as_str())
                        })
                    {
                        out.push(XNode::Node(id));
                    }
                }
                Value::Nodes(out)
            }
            "local-name" | "name" | "namespace-uri" => {
                arity(n <= 1)?;
                let Some(m) = node_arg()? else {
                    return Ok(Value::Str(String::new()));
                };
                Value::Str(match name {
                    "local-name" => self.d.local_name(m),
                    "name" => self.d.qname(m),
                    _ => self.d.ns_uri(m).unwrap_or("").to_string(),
                })
            }
            "string" => {
                arity(n <= 1)?;
                Value::Str(str_arg(0)?)
            }
            "concat" => {
                arity(n >= 2)?;
                let mut s = String::new();
                for i in 0..n {
                    s.push_str(&str_arg(i)?);
                }
                Value::Str(s)
            }
            "starts-with" | "contains" | "substring-before" | "substring-after" => {
                arity(n == 2)?;
                let (a, b) = (str_arg(0)?, str_arg(1)?);
                match name {
                    "starts-with" => Value::Bool(a.starts_with(&b)),
                    "contains" => Value::Bool(a.contains(&b)),
                    "substring-before" => {
                        Value::Str(a.find(&b).map_or(String::new(), |i| a[..i].to_string()))
                    }
                    _ => Value::Str(
                        a.find(&b)
                            .map_or(String::new(), |i| a[i + b.len()..].to_string()),
                    ),
                }
            }
            "substring" => {
                arity(n == 2 || n == 3)?;
                let s = str_arg(0)?;
                let start = xpath_round(self.to_num(&arg(1)?));
                let end = if n == 3 {
                    start + xpath_round(self.to_num(&arg(2)?))
                } else {
                    f64::INFINITY
                };
                Value::Str(
                    s.chars()
                        .enumerate()
                        .filter(|&(i, _)| {
                            let p = (i + 1) as f64;
                            p >= start && p < end
                        })
                        .map(|(_, ch)| ch)
                        .collect(),
                )
            }
            "string-length" => {
                arity(n <= 1)?;
                Value::Num(str_arg(0)?.chars().count() as f64)
            }
            "normalize-space" => {
                arity(n <= 1)?;
                let s = str_arg(0)?;
                Value::Str(
                    s.split([' ', '\t', '\r', '\n'])
                        .filter(|w| !w.is_empty())
                        .collect::<Vec<_>>()
                        .join(" "),
                )
            }
            "translate" => {
                arity(n == 3)?;
                let (s, from, to) = (str_arg(0)?, str_arg(1)?, str_arg(2)?);
                let from: Vec<char> = from.chars().collect();
                let to: Vec<char> = to.chars().collect();
                Value::Str(
                    s.chars()
                        .filter_map(|ch| match from.iter().position(|&f| f == ch) {
                            Some(i) => to.get(i).copied(),
                            None => Some(ch),
                        })
                        .collect(),
                )
            }
            "boolean" => {
                arity(n == 1)?;
                Value::Bool(self.to_bool(&arg(0)?))
            }
            "not" => {
                arity(n == 1)?;
                Value::Bool(!self.to_bool(&arg(0)?))
            }
            "true" | "false" => {
                arity(n == 0)?;
                Value::Bool(name == "true")
            }
            "lang" => {
                arity(n == 1)?;
                let want = str_arg(0)?.to_ascii_lowercase();
                let mut cur = Some(XDoc::base(c.node));
                let mut lang = None;
                while let Some(id) = cur {
                    if let Some(e) = self.d.element(id)
                        && let Some(a) = (e.attrs.iter())
                            .find(|a| a.prefix.as_deref() == Some("xml") && a.name == "lang")
                    {
                        lang = Some(a.value.to_ascii_lowercase());
                        break;
                    }
                    cur = self.d.doc.nodes[id].parent;
                }
                Value::Bool(lang.is_some_and(|l| {
                    l.starts_with(&want)
                        && (l.len() == want.len() || l.as_bytes()[want.len()] == b'-')
                }))
            }
            "number" => {
                arity(n <= 1)?;
                if n == 0 {
                    Value::Num(string_to_number(&self.d.node_string(c.node)))
                } else {
                    Value::Num(self.to_num(&arg(0)?))
                }
            }
            "sum" => {
                arity(n == 1)?;
                let set = self.nodes(arg(0)?)?;
                Value::Num(
                    set.iter()
                        .map(|&m| string_to_number(&self.d.node_string(m)))
                        .sum(),
                )
            }
            "floor" | "ceiling" | "round" => {
                arity(n == 1)?;
                let x = self.to_num(&arg(0)?);
                Value::Num(match name {
                    "floor" => x.floor(),
                    "ceiling" => x.ceil(),
                    _ => xpath_round(x),
                })
            }
            _ => return Err("Unregistered function"),
        })
    }
}

/// xmlXPathRoundFunction.
fn xpath_round(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() {
        return x;
    }
    if (-0.5..0.5).contains(&x) {
        return x * 0.0;
    }
    let r = x.floor();
    if x - r >= 0.5 { r + 1.0 } else { r }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(xml: &str, path: &str) -> Vec<String> {
        let d = parse_document(xml, &mut Vec::new()).unwrap();
        match compile(path)
            .unwrap()
            .eval(&d, &[], XNode::Node(0))
            .unwrap()
        {
            Value::Nodes(n) => n.into_iter().map(|m| d.node_xml(m)).collect(),
            v => vec![format!("{v:?}")],
        }
    }

    /// fuzz: deeply nested or chained expressions overflowed the stack.
    #[test]
    fn deep_expressions_are_refused() {
        const SIZE: usize = 16 << 20;
        std::thread::Builder::new()
            .stack_size(SIZE)
            .spawn(|| {
                errors::stack::set_stack_base(SIZE);
                for e in [
                    format!("{}1{}", "(".repeat(100_000), ")".repeat(100_000)),
                    "-".repeat(100_000) + "1",
                    "1+".repeat(100_000) + "1",
                    "a|".repeat(100_000) + "a",
                    "a[".repeat(100_000) + "a" + &"]".repeat(100_000),
                ] {
                    let m = compile_msg(&e).err();
                    assert_eq!(m, Some(RECURSION_ERR), "{}", &e[..20]);
                }
                assert!(compile_msg(&format!("{}1{}", "(".repeat(100), ")".repeat(100))).is_ok());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn paths() {
        assert_eq!(
            run("<a>one <b>two</b> three <b>etc</b></a>", "//b"),
            ["<b>two</b>", "<b>etc</b>"]
        );
        assert_eq!(run("<root><sub/><sub/></root>", "count(//*)"), ["Num(3.0)"]);
        assert_eq!(run("<root/>", "root"), ["<root/>"]);
        assert_eq!(run("<root/>", "/nosuchtag"), Vec::<String>::new());
        assert_eq!(
            run("<r><a>1</a><a>2</a><a>3</a></r>", "/r/a[last()]/text()"),
            ["3"]
        );
        assert_eq!(run("<r><a>1</a><a>2</a></r>", "//a[. = 2]"), ["<a>2</a>"]);
        assert_eq!(
            run(
                "<r><a>1</a><b/><a>2</a></r>",
                "/r/b/preceding-sibling::*[1]"
            ),
            ["<a>1</a>"]
        );
        assert_eq!(
            run(
                r#"<root xmlns:foo="http://127.0.0.1"/>"#,
                "//namespace::foo"
            ),
            ["http://127.0.0.1"]
        );
        assert_eq!(
            run(
                r#"<l:d xmlns:l="u1" xmlns="u2"><l:p i="1"><x>a</x></l:p><l:p i="2"/></l:d>"#,
                "/*/*"
            ),
            [
                r#"<l:p xmlns:l="u1" xmlns="u2" i="1"><x>a</x></l:p>"#,
                r#"<l:p xmlns:l="u1" i="2"/>"#
            ]
        );
        assert_eq!(
            run("<e>pre<n/></e>", "/"),
            ["<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<e>pre<n/></e>\n"]
        );
        assert_eq!(
            run("<a x='1' y='2'/>", "sum(/a/@*) * 2 div 4"),
            ["Num(1.5)"]
        );
        assert_eq!(
            run("<a/>", "substring('12345', 1.5, 2.6)"),
            ["Str(\"234\")"]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(number_to_string(3.0), "3");
        assert_eq!(number_to_string(0.5), "0.5");
        assert_eq!(number_to_string(-0.0), "0");
        assert_eq!(number_to_string(1e10), "1e+10");
        assert_eq!(number_to_string(f64::NAN), "NaN");
        assert_eq!(number_to_string(1.0 / 3.0), "0.333333333333333");
        assert!(string_to_number(" 12.5 ") == 12.5);
        assert!(string_to_number("x").is_nan());
    }
}
