//! XML documents and XPath 1.0 on the server's XML engine (what stock
//! links libxml2 for): parse a document, compile and evaluate an XPath
//! expression, take the result as nodes, a string, a number or a boolean,
//! and serialize nodes. contrib xml2 uses it.
//!
//! A server built without XML support (Cargo feature `xml` off, like stock
//! without `--with-libxml`) fails [`Document::parse`] and [`XPath::compile`]
//! with stock's `unsupported XML feature` error (`FEATURE_NOT_SUPPORTED`).

use crate::Result;

/// A node of a [`Document`] as XPath sees it: a tree node (the document,
/// an element, text, ...), an attribute or a namespace node. Only
/// meaningful for the document it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Node(Repr);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(not(feature = "xml"), allow(dead_code))]
enum Repr {
    Node(usize),
    Attr(usize, usize),
    Ns(usize, usize),
}

/// An XPath result (`xmlXPathObject`).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// A node-set, in document order.
    Nodes(Vec<Node>),
    Bool(bool),
    Number(f64),
    String(String),
}

impl Value {
    /// `xmlXPathCastToBoolean`.
    pub fn to_bool(&self) -> bool {
        match self {
            Value::Nodes(n) => !n.is_empty(),
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::String(s) => !s.is_empty(),
        }
    }
}

/// A parsed document.
pub struct Document(Host);

/// A compiled XPath 1.0 expression.
pub struct XPath(HostXPath);

#[cfg(feature = "xml")]
type Host = ::xml::xpath::XDoc;
#[cfg(feature = "xml")]
type HostXPath = ::xml::xpath::XPath;
#[cfg(not(feature = "xml"))]
enum Host {}
#[cfg(not(feature = "xml"))]
enum HostXPath {}

/// xml.c `NO_XML_SUPPORT()`.
#[cfg(not(feature = "xml"))]
fn unsupported() -> crate::Error {
    crate::error!(
        crate::sqlstate::FEATURE_NOT_SUPPORTED,
        "unsupported XML feature"
    )
    .detail(
        "This functionality requires the server to be built with libxml support.",
        vec![],
    )
}

#[cfg(feature = "xml")]
impl Node {
    fn host(self) -> ::xml::xpath::XNode {
        use ::xml::xpath::XNode;
        match self.0 {
            Repr::Node(id) => XNode::Node(id),
            Repr::Attr(e, i) => XNode::Attr(e, i),
            Repr::Ns(e, k) => XNode::Ns(e, k),
        }
    }
    fn from_host(n: ::xml::xpath::XNode) -> Node {
        use ::xml::xpath::XNode;
        Node(match n {
            XNode::Node(id) => Repr::Node(id),
            XNode::Attr(e, i) => Repr::Attr(e, i),
            XNode::Ns(e, k) => Repr::Ns(e, k),
        })
    }
}

impl Document {
    /// Parse `text` as a document (an XML declaration allowed), as xml.c's
    /// XPath functions do; not well-formed: `could not parse XML document`
    /// (`INVALID_XML_DOCUMENT`) with libxml's messages as the DETAIL.
    pub fn parse(text: &str) -> Result<Document> {
        #[cfg(feature = "xml")]
        {
            // warnings (libxml's, not errors) are dropped, as libxml's
            // generic handler does outside the xml type
            crate::host::result(::xml::xpath::parse_document(text, &mut Vec::new())).map(Document)
        }
        #[cfg(not(feature = "xml"))]
        {
            let _ = text;
            Err(unsupported())
        }
    }

    /// The document node (XPath's `/`).
    pub fn root(&self) -> Node {
        Node(Repr::Node(0))
    }

    /// The document element (`xmlDocGetRootElement`).
    pub fn root_element(&self) -> Option<Node> {
        #[cfg(feature = "xml")]
        return self.0.doc.root_element().map(|id| Node(Repr::Node(id)));
        #[cfg(not(feature = "xml"))]
        match self.0 {}
    }

    /// Evaluate `xpath` with `context` as the context node
    /// (`xmlXPathCompiledEval`); a run-time error is `could not create
    /// XPath object` with libxml's message as the DETAIL.
    pub fn eval(&self, xpath: &XPath, context: Node) -> Result<Value> {
        #[cfg(feature = "xml")]
        {
            use ::xml::xpath::Value as V;
            let v = crate::host::result(xpath.0.eval(&self.0, &[], context.host()))?;
            Ok(match v {
                V::Nodes(n) => Value::Nodes(n.into_iter().map(Node::from_host).collect()),
                V::Bool(b) => Value::Bool(b),
                V::Num(n) => Value::Number(n),
                V::Str(s) => Value::String(s),
            })
        }
        #[cfg(not(feature = "xml"))]
        {
            let _ = (xpath, context);
            match self.0 {}
        }
    }

    /// A node's string-value (`xmlXPathCastNodeToString`).
    pub fn string_value(&self, node: Node) -> String {
        #[cfg(feature = "xml")]
        return self.0.node_string(node.host());
        #[cfg(not(feature = "xml"))]
        {
            let _ = node;
            match self.0 {}
        }
    }

    /// `xmlXPathCastToString` of a result of this document.
    pub fn to_string(&self, v: &Value) -> String {
        #[cfg(feature = "xml")]
        return match v {
            Value::Nodes(n) => n.first().map_or(String::new(), |&f| self.string_value(f)),
            Value::Bool(b) => if *b { "true" } else { "false" }.into(),
            Value::Number(n) => ::xml::xpath::number_to_string(*n),
            Value::String(s) => s.clone(),
        };
        #[cfg(not(feature = "xml"))]
        {
            let _ = v;
            match self.0 {}
        }
    }

    /// `xmlXPathCastToNumber` of a result of this document (NaN when it is
    /// not a number).
    pub fn to_number(&self, v: &Value) -> f64 {
        #[cfg(feature = "xml")]
        return match v {
            Value::Bool(b) => f64::from(u8::from(*b)),
            Value::Number(n) => *n,
            _ => ::xml::xpath::string_to_number(&self.to_string(v)),
        };
        #[cfg(not(feature = "xml"))]
        {
            let _ = v;
            match self.0 {}
        }
    }

    /// The node serialized in place (`xmlNodeDump(buf, doc, node, 1, 0)`):
    /// namespace declarations only where they are written, an attribute as
    /// ` name="value"`, the document node with its XML declaration and a
    /// namespace node as its URI.
    pub fn dump(&self, node: Node) -> String {
        #[cfg(feature = "xml")]
        return self.0.node_dump(node.host());
        #[cfg(not(feature = "xml"))]
        {
            let _ = node;
            match self.0 {}
        }
    }
}

impl XPath {
    /// Compile an XPath 1.0 expression (`xmlXPathCtxtCompile`); invalid:
    /// `invalid XPath expression` (`INVALID_ARGUMENT_FOR_XQUERY`) with
    /// libxml's message as the DETAIL.
    pub fn compile(src: &str) -> Result<XPath> {
        #[cfg(feature = "xml")]
        return crate::host::result(::xml::xpath::compile(src)).map(XPath);
        #[cfg(not(feature = "xml"))]
        {
            let _ = src;
            Err(unsupported())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "xml"))]
    #[test]
    fn unsupported_without_feature() {
        let e = Document::parse("<a/>").err().unwrap();
        assert_eq!(e.message.id, "unsupported XML feature");
        assert!(XPath::compile("/a").is_err());
    }

    #[cfg(feature = "xml")]
    #[test]
    fn parse_eval_dump() {
        let d = Document::parse(r#"<a x="1"><b>t&amp;</b><b/><?p d?></a>"#).unwrap();
        let root = d.root_element().unwrap();
        let v = d.eval(&XPath::compile("b|@x").unwrap(), root).unwrap();
        let Value::Nodes(n) = &v else { panic!("{v:?}") };
        let dumped: Vec<String> = n.iter().map(|&n| d.dump(n)).collect();
        assert_eq!(dumped, [r#" x="1""#, "<b>t&amp;</b>", "<b/>"]);
        assert_eq!(d.string_value(n[1]), "t&");
        assert_eq!(d.to_string(&v), "1");
        assert_eq!(d.to_number(&v), 1.0);
        assert!(v.to_bool());
        let v = d
            .eval(&XPath::compile("count(b) > 1").unwrap(), root)
            .unwrap();
        assert_eq!(v, Value::Bool(true));
        assert!(d.to_number(&Value::String("x".into())).is_nan());
        assert_eq!(
            d.dump(d.root()),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<a x=\"1\"><b>t&amp;</b><b/><?p d?></a>\n"
        );
        let e = Document::parse("<a>").err().unwrap();
        assert_eq!(e.message.id, "could not parse XML document");
        let e = XPath::compile("/a[").err().unwrap();
        assert_eq!(e.message.id, "invalid XPath expression");
    }
}
