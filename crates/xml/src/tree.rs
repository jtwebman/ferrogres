//! The parsed tree (an arena, so an XPath engine can walk parents and
//! siblings by index) and its serialization as libxml's xmlsave.c writes it.

/// Index of a node in [`Document::nodes`]; 0 is the document node.
pub type NodeId = usize;

#[derive(Clone, Debug, PartialEq)]
pub struct Attr {
    pub prefix: Option<String>,
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub prefix: Option<String>,
    /// Local name.
    pub name: String,
    /// Namespace declarations on this element (`xmlns`, `xmlns:p`), in order.
    pub ns: Vec<(Option<String>, String)>,
    pub attrs: Vec<Attr>,
}

impl Element {
    pub fn qname(&self) -> String {
        qname(self.prefix.as_deref(), &self.name)
    }
}

pub(crate) fn qname(prefix: Option<&str>, name: &str) -> String {
    match prefix {
        Some(p) => format!("{p}:{name}"),
        None => name.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DocType {
    pub name: String,
    pub public_id: Option<String>,
    pub system_id: Option<String>,
    /// The internal subset's declarations, each as xmlsave.c dumps it.
    pub subset: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Document,
    Element(Element),
    Text(String),
    CData(String),
    Comment(String),
    Pi {
        target: String,
        data: Option<String>,
    },
    /// An entity reference left in place (`&nbsp;` with an unread DTD).
    EntityRef(String),
    DocType(DocType),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: Kind,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
}

/// A parsed document or content fragment: node 0 holds the top-level nodes.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub nodes: Vec<Node>,
    /// From the XML declaration (`None`: no declaration).
    pub version: Option<String>,
    pub encoding: Option<String>,
    /// 1 yes, 0 no, -1 not given.
    pub standalone: i32,
}

impl Default for Document {
    fn default() -> Self {
        Document {
            nodes: vec![Node {
                kind: Kind::Document,
                parent: None,
                children: Vec::new(),
            }],
            version: None,
            encoding: None,
            standalone: -1,
        }
    }
}

impl Document {
    pub fn add(&mut self, parent: NodeId, kind: Kind) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node {
            kind,
            parent: Some(parent),
            children: Vec::new(),
        });
        self.nodes[parent].children.push(id);
        id
    }

    /// Appends text to `parent`, merged into its last child if that is text
    /// (xmlSAX2Characters).
    pub fn add_text(&mut self, parent: NodeId, s: &str) {
        if let Some(&last) = self.nodes[parent].children.last()
            && let Kind::Text(t) = &mut self.nodes[last].kind
        {
            t.push_str(s);
            return;
        }
        self.add(parent, Kind::Text(s.to_string()));
    }

    /// Copies `id` of `other` (and its subtree) under `parent`.
    pub(crate) fn graft(&mut self, parent: NodeId, other: &Document, id: NodeId) {
        if let Kind::Text(t) = &other.nodes[id].kind {
            return self.add_text(parent, t);
        }
        let n = self.add(parent, other.nodes[id].kind.clone());
        for &c in &other.nodes[id].children {
            self.graft(n, other, c);
        }
    }

    /// The root element, if any.
    pub fn root_element(&self) -> Option<NodeId> {
        (self.nodes[0].children.iter().copied())
            .find(|&c| matches!(self.nodes[c].kind, Kind::Element(_)))
    }
}

/// How text and attribute values are escaped (xmlsave.c's `escape` choice).
#[derive(Clone, Copy)]
pub(crate) struct Escape {
    /// Text through xmlEscapeEntities (non-ASCII as `&#x..;`) rather than
    /// xmlEscapeContent.
    pub text_entities: bool,
    /// Non-ASCII attribute characters as `&#x..;` (the document has no
    /// encoding).
    pub attr_non_ascii: bool,
}

/// An xmlSaveCtxt with XML_SAVE_FORMAT.
pub(crate) struct Saver<'a> {
    pub doc: &'a Document,
    pub out: String,
    pub format: bool,
    pub level: i32,
    pub esc: Escape,
}

fn hex_ref(out: &mut String, c: u32) {
    out.push_str(&format!("&#x{c:X};"));
}

/// xmlEscapeEntities / xmlEscapeContent.
pub(crate) fn escape_text(out: &mut String, s: &str, entities: bool) {
    for ch in s.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\r' if !entities => out.push_str("&#13;"),
            '\n' | '\t' => out.push(ch),
            c if entities && ((c as u32) < 0x20 || (c as u32) >= 0x80) => hex_ref(out, c as u32),
            c => out.push(c),
        }
    }
}

/// xmlBufAttrSerializeTxtContent.
pub(crate) fn escape_attr(out: &mut String, s: &str, non_ascii: bool) {
    for ch in s.chars() {
        match ch {
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            c if non_ascii && (c as u32) >= 0x80 => hex_ref(out, c as u32),
            c => out.push(c),
        }
    }
}

/// xmlBufWriteQuotedString.
pub(crate) fn quoted(out: &mut String, s: &str) {
    if s.contains('"') {
        if s.contains('\'') {
            out.push('"');
            out.push_str(&s.replace('"', "&quot;"));
            out.push('"');
        } else {
            out.push('\'');
            out.push_str(s);
            out.push('\'');
        }
    } else {
        out.push('"');
        out.push_str(s);
        out.push('"');
    }
}

impl Saver<'_> {
    fn indent(&mut self) {
        // xmlTreeIndentString "  ", MAX_INDENT 60
        for _ in 0..self.level.clamp(0, 30) {
            self.out.push_str("  ");
        }
    }

    /// xmlNodeDumpOutputInternal.
    pub fn node(&mut self, id: NodeId, root: bool) {
        let doc = self.doc;
        let n = &doc.nodes[id];
        match &n.kind {
            Kind::Document => {
                for &c in &n.children {
                    self.node(c, false);
                }
            }
            Kind::Element(e) => {
                if !root && self.format {
                    self.indent();
                }
                let name = e.qname();
                self.out.push('<');
                self.out.push_str(&name);
                for (p, uri) in &e.ns {
                    self.out.push_str(" xmlns");
                    if let Some(p) = p {
                        self.out.push(':');
                        self.out.push_str(p);
                    }
                    self.out.push('=');
                    quoted(&mut self.out, uri);
                }
                for a in &e.attrs {
                    self.out.push(' ');
                    self.out.push_str(&qname(a.prefix.as_deref(), &a.name));
                    self.out.push_str("=\"");
                    escape_attr(&mut self.out, &a.value, self.esc.attr_non_ascii);
                    self.out.push('"');
                }
                if n.children.is_empty() {
                    self.out.push_str("/>");
                    return;
                }
                let saved = self.format;
                if self.format
                    && n.children.iter().any(|&c| {
                        matches!(
                            doc.nodes[c].kind,
                            Kind::Text(_) | Kind::CData(_) | Kind::EntityRef(_)
                        )
                    })
                {
                    self.format = false;
                }
                self.out.push('>');
                if self.format {
                    self.out.push('\n');
                }
                if self.level >= 0 {
                    self.level += 1;
                }
                for &c in &n.children {
                    self.node(c, false);
                    if self.format {
                        self.out.push('\n');
                    }
                }
                if self.level > 0 {
                    self.level -= 1;
                }
                if self.format {
                    self.indent();
                }
                self.out.push_str("</");
                self.out.push_str(&name);
                self.out.push('>');
                self.format = saved;
            }
            Kind::Text(t) => escape_text(&mut self.out, t, self.esc.text_entities),
            Kind::Pi { target, data } => {
                if !root && self.format {
                    self.indent();
                }
                self.out.push_str("<?");
                self.out.push_str(target);
                if let Some(d) = data {
                    self.out.push(' ');
                    self.out.push_str(d);
                }
                self.out.push_str("?>");
            }
            Kind::Comment(c) => {
                if !root && self.format {
                    self.indent();
                }
                self.out.push_str("<!--");
                self.out.push_str(c);
                self.out.push_str("-->");
            }
            Kind::EntityRef(name) => {
                self.out.push('&');
                self.out.push_str(name);
                self.out.push(';');
            }
            Kind::CData(c) => {
                if c.is_empty() {
                    self.out.push_str("<![CDATA[]]>");
                }
                // a "]]>" inside splits the section after "]]"
                let mut rest = c.as_str();
                while !rest.is_empty() {
                    let cut = rest.find("]]>").map_or(rest.len(), |i| i + 2);
                    self.out.push_str("<![CDATA[");
                    self.out.push_str(&rest[..cut]);
                    self.out.push_str("]]>");
                    rest = &rest[cut..];
                }
            }
            Kind::DocType(d) => {
                // xmlDtdDumpOutput
                self.out.push_str("<!DOCTYPE ");
                self.out.push_str(&d.name);
                if let Some(p) = &d.public_id {
                    self.out.push_str(" PUBLIC ");
                    quoted(&mut self.out, p);
                    self.out.push(' ');
                    quoted(&mut self.out, d.system_id.as_deref().unwrap_or(""));
                } else if let Some(s) = &d.system_id {
                    self.out.push_str(" SYSTEM ");
                    quoted(&mut self.out, s);
                }
                if d.subset.is_empty() {
                    self.out.push('>');
                } else {
                    self.out.push_str(" [\n");
                    for decl in &d.subset {
                        self.out.push_str(decl);
                    }
                    self.out.push_str("]>");
                }
            }
        }
    }
}
