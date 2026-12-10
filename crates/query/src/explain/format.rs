//! EXPLAIN's output formats: src/backend/commands/explain_format.c. One
//! [`Out`] collects the text of a whole EXPLAIN; properties, groups and
//! lists come out as text, XML, JSON or YAML.

/// `ExplainFormat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Xml,
    Json,
    Yaml,
}

/// The output buffer and formatting state of an `ExplainState`.
pub struct Out {
    pub format: Format,
    pub buf: String,
    pub indent: usize,
    /// `grouping_stack` (JSON, YAML).
    stack: Vec<bool>,
}

impl Out {
    pub fn new(format: Format) -> Out {
        Out {
            format,
            buf: String::new(),
            indent: 0,
            stack: Vec::new(),
        }
    }

    fn spaces(&mut self, n: usize) {
        self.buf.extend(std::iter::repeat_n(' ', n));
    }

    /// `ExplainIndentText`.
    pub fn indent_text(&mut self) {
        if self.buf.is_empty() || self.buf.ends_with('\n') {
            self.spaces(self.indent * 2);
        }
    }

    /// `ExplainJSONLineEnding`.
    fn json_line_ending(&mut self) {
        let top = self.stack.last_mut().expect("grouping stack");
        if *top {
            self.buf.push(',');
        } else {
            *top = true;
        }
        self.buf.push('\n');
    }

    /// `ExplainYAMLLineStarting`.
    fn yaml_line_starting(&mut self) {
        let top = self.stack.last_mut().expect("grouping stack");
        if !*top {
            *top = true;
        } else {
            self.buf.push('\n');
            self.spaces(self.indent * 2);
        }
    }

    /// `ExplainXMLTag`.
    fn xml_tag(&mut self, tag: &str, closing: bool, immediate: bool, nowhitespace: bool) {
        if !nowhitespace {
            self.spaces(2 * self.indent);
        }
        self.buf.push('<');
        if closing {
            self.buf.push('/');
        }
        for c in tag.chars() {
            self.buf
                .push(if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                    c
                } else {
                    '-'
                });
        }
        if immediate {
            self.buf.push_str(" /");
        }
        self.buf.push('>');
        if !nowhitespace {
            self.buf.push('\n');
        }
    }

    /// `ExplainPropertyList`.
    pub fn list(&mut self, label: &str, data: &[String]) {
        match self.format {
            Format::Text => {
                self.indent_text();
                self.buf.push_str(label);
                self.buf.push_str(": ");
                self.buf.push_str(&data.join(", "));
                self.buf.push('\n');
            }
            Format::Xml => {
                self.xml_tag(label, false, false, false);
                for d in data {
                    self.spaces(self.indent * 2 + 2);
                    self.buf.push_str("<Item>");
                    self.buf.push_str(&escape_xml(d));
                    self.buf.push_str("</Item>\n");
                }
                self.xml_tag(label, true, false, false);
            }
            Format::Json => {
                self.json_line_ending();
                self.spaces(self.indent * 2);
                escape_json(&mut self.buf, label);
                self.buf.push_str(": [");
                for (i, d) in data.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    escape_json(&mut self.buf, d);
                }
                self.buf.push(']');
            }
            Format::Yaml => {
                self.yaml_line_starting();
                self.buf.push_str(label);
                self.buf.push_str(": ");
                for d in data {
                    self.buf.push('\n');
                    self.spaces(self.indent * 2 + 2);
                    self.buf.push_str("- ");
                    escape_json(&mut self.buf, d);
                }
            }
        }
    }

    /// `ExplainPropertyListNested`: an unlabeled list in JSON and YAML.
    pub fn list_nested(&mut self, label: &str, data: &[String]) {
        let open = match self.format {
            Format::Text | Format::Xml => return self.list(label, data),
            Format::Json => {
                self.json_line_ending();
                self.spaces(self.indent * 2);
                "["
            }
            Format::Yaml => {
                self.yaml_line_starting();
                "- ["
            }
        };
        self.buf.push_str(open);
        for (i, d) in data.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            escape_json(&mut self.buf, d);
        }
        self.buf.push(']');
    }

    /// `ExplainProperty`.
    fn property(&mut self, label: &str, unit: Option<&str>, value: &str, numeric: bool) {
        match self.format {
            Format::Text => {
                self.indent_text();
                self.buf.push_str(label);
                self.buf.push_str(": ");
                self.buf.push_str(value);
                if let Some(u) = unit {
                    self.buf.push(' ');
                    self.buf.push_str(u);
                }
                self.buf.push('\n');
            }
            Format::Xml => {
                self.spaces(self.indent * 2);
                self.xml_tag(label, false, false, true);
                self.buf.push_str(&escape_xml(value));
                self.xml_tag(label, true, false, true);
                self.buf.push('\n');
            }
            Format::Json => {
                self.json_line_ending();
                self.spaces(self.indent * 2);
                escape_json(&mut self.buf, label);
                self.buf.push_str(": ");
                if numeric {
                    self.buf.push_str(value);
                } else {
                    escape_json(&mut self.buf, value);
                }
            }
            Format::Yaml => {
                self.yaml_line_starting();
                self.buf.push_str(label);
                self.buf.push_str(": ");
                if numeric {
                    self.buf.push_str(value);
                } else {
                    escape_json(&mut self.buf, value);
                }
            }
        }
    }

    /// `ExplainPropertyText`.
    pub fn text(&mut self, label: &str, value: &str) {
        self.property(label, None, value, false);
    }

    /// `ExplainPropertyInteger`.
    pub fn integer(&mut self, label: &str, unit: Option<&str>, value: i64) {
        self.property(label, unit, &value.to_string(), true);
    }

    /// `ExplainPropertyUInteger`.
    pub fn uinteger(&mut self, label: &str, unit: Option<&str>, value: u64) {
        self.property(label, unit, &value.to_string(), true);
    }

    /// `ExplainPropertyFloat`.
    pub fn float(&mut self, label: &str, unit: Option<&str>, value: f64, digits: usize) {
        self.property(label, unit, &format!("{value:.digits$}"), true);
    }

    /// `ExplainPropertyBool`.
    pub fn boolean(&mut self, label: &str, value: bool) {
        self.property(label, None, if value { "true" } else { "false" }, true);
    }

    /// `ExplainOpenGroup`.
    pub fn open_group(&mut self, objtype: &str, labelname: Option<&str>, labeled: bool) {
        match self.format {
            Format::Text => {}
            Format::Xml => {
                self.xml_tag(objtype, false, false, false);
                self.indent += 1;
            }
            Format::Json => {
                self.json_line_ending();
                self.spaces(2 * self.indent);
                if let Some(l) = labelname {
                    escape_json(&mut self.buf, l);
                    self.buf.push_str(": ");
                }
                self.buf.push(if labeled { '{' } else { '[' });
                self.stack.push(false);
                self.indent += 1;
            }
            Format::Yaml => {
                self.yaml_line_starting();
                match labelname {
                    Some(l) => {
                        self.buf.push_str(l);
                        self.buf.push_str(": ");
                        self.stack.push(true);
                    }
                    None => {
                        self.buf.push_str("- ");
                        self.stack.push(false);
                    }
                }
                self.indent += 1;
            }
        }
    }

    /// `ExplainCloseGroup`.
    pub fn close_group(&mut self, objtype: &str, labeled: bool) {
        match self.format {
            Format::Text => {}
            Format::Xml => {
                self.indent -= 1;
                self.xml_tag(objtype, true, false, false);
            }
            Format::Json => {
                self.indent -= 1;
                self.buf.push('\n');
                self.spaces(2 * self.indent);
                self.buf.push(if labeled { '}' } else { ']' });
                self.stack.pop();
            }
            Format::Yaml => {
                self.indent -= 1;
                self.stack.pop();
            }
        }
    }

    /// `ExplainBeginOutput`.
    pub fn begin(&mut self) {
        match self.format {
            Format::Text => {}
            Format::Xml => {
                self.buf
                    .push_str("<explain xmlns=\"http://www.postgresql.org/2009/explain\">\n");
                self.indent += 1;
            }
            Format::Json => {
                self.buf.push('[');
                self.stack.push(false);
                self.indent += 1;
            }
            Format::Yaml => self.stack.push(false),
        }
    }

    /// `ExplainEndOutput`.
    pub fn end(&mut self) {
        match self.format {
            Format::Text => {}
            Format::Xml => {
                self.indent -= 1;
                self.buf.push_str("</explain>");
            }
            Format::Json => {
                self.indent -= 1;
                self.buf.push_str("\n]");
                self.stack.pop();
            }
            Format::Yaml => {
                self.stack.pop();
            }
        }
    }
}

/// `escape_json` (json.c).
pub fn escape_json(buf: &mut String, s: &str) {
    buf.push('"');
    for c in s.chars() {
        match c {
            '\u{8}' => buf.push_str("\\b"),
            '\u{c}' => buf.push_str("\\f"),
            '\n' => buf.push_str("\\n"),
            '\r' => buf.push_str("\\r"),
            '\t' => buf.push_str("\\t"),
            '"' => buf.push_str("\\\""),
            '\\' => buf.push_str("\\\\"),
            c if (c as u32) < 0x20 => buf.push_str(&format!("\\u{:04x}", c as u32)),
            c => buf.push(c),
        }
    }
    buf.push('"');
}

/// `escape_xml` (xml.c).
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
