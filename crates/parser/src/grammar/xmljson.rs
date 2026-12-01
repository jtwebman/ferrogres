//! XML and SQL/JSON syntax: the XML functions and XMLTABLE, the JSON
//! constructors, JSON(), JSON_SCALAR, JSON_SERIALIZE, JSON_QUERY /
//! JSON_EXISTS / JSON_VALUE, JSON_OBJECTAGG / JSON_ARRAYAGG, JSON_TABLE.

use super::common::defelem;
use super::expr::{a_const, func_call, int_const, string_const};
use super::*;
use errors::sqlstate;

/// XML_STANDALONE_* (utils/xml.h)
const XML_STANDALONE_YES: i32 = 0;
const XML_STANDALONE_NO: i32 = 1;
const XML_STANDALONE_NO_VALUE: i32 = 2;
const XML_STANDALONE_OMITTED: i32 = 3;

/// Keywords that start an XML/JSON func_expr_common_subexpr (before '(').
pub(crate) fn is_xml_json_func(k: K) -> bool {
    matches!(
        k,
        K::XMLCONCAT
            | K::XMLELEMENT
            | K::XMLEXISTS
            | K::XMLFOREST
            | K::XMLPARSE
            | K::XMLPI
            | K::XMLROOT
            | K::XMLSERIALIZE
            | K::JSON_OBJECT
            | K::JSON_ARRAY
            | K::JSON
            | K::JSON_SCALAR
            | K::JSON_SERIALIZE
            | K::JSON_QUERY
            | K::JSON_EXISTS
            | K::JSON_VALUE
    )
}

fn default_format() -> JsonFormat {
    JsonFormat {
        format_type: JsonFormatType::Default,
        encoding: JsonEncoding::Default,
        location: -1,
    }
}

fn xml_expr(
    op: XmlExprOp,
    name: Option<String>,
    named_args: Vec<ResTarget>,
    args: Vec<Node>,
    location: Loc,
) -> Node {
    Node::XmlExpr(Box::new(XmlExpr {
        op,
        name,
        named_args,
        args,
        xmloption: XmlOptionType::Document,
        indent: false,
        location,
    }))
}

impl Parser<'_, '_> {
    /// An XML/JSON func_expr_common_subexpr, after its keyword (at `loc`).
    pub(crate) fn xml_json_func(&mut self, k: K, loc: Loc) -> Result<Node> {
        self.expect(T::Ch('('))?;
        let n = match k {
            K::XMLCONCAT => xml_expr(XmlExprOp::Concat, None, Vec::new(), self.expr_list()?, loc),
            K::XMLELEMENT | K::XMLPI => {
                self.expect_kw(K::NAME_P)?;
                let name = Some(self.col_label()?);
                let mut attrs = Vec::new();
                let mut args = Vec::new();
                if self.eat(T::Ch(','))? {
                    if k == K::XMLPI {
                        args.push(self.a_expr()?);
                    } else {
                        if self.kw(K::XMLATTRIBUTES)? && self.tok_n(1)? == T::Ch('(') {
                            self.skip()?;
                            self.expect(T::Ch('('))?;
                            attrs = self.labeled_expr_list()?;
                            self.expect(T::Ch(')'))?;
                            if self.eat(T::Ch(','))? {
                                args = self.expr_list()?;
                            }
                        } else {
                            args = self.expr_list()?;
                        }
                    }
                }
                let op = if k == K::XMLPI {
                    XmlExprOp::Pi
                } else {
                    XmlExprOp::Element
                };
                xml_expr(op, name, attrs, args, loc)
            }
            K::XMLEXISTS => {
                let path = self.c_expr()?;
                let doc = self.xmlexists_argument()?;
                Node::FuncCall(Box::new(func_call(
                    expr::system_name("xmlexists"),
                    vec![path, doc],
                    CoercionForm::SqlSyntax,
                    loc,
                )))
            }
            K::XMLFOREST => {
                let v = self.labeled_expr_list()?;
                xml_expr(XmlExprOp::Forest, None, v, Vec::new(), loc)
            }
            K::XMLPARSE => {
                let opt = self.document_or_content()?;
                let e = self.a_expr()?;
                let ws = match self.tok()? {
                    T::Kw(K::PRESERVE) => {
                        self.skip()?;
                        self.expect_kw(K::WHITESPACE_P)?;
                        true
                    }
                    T::Kw(K::STRIP_P) => {
                        self.skip()?;
                        self.expect_kw(K::WHITESPACE_P)?;
                        false
                    }
                    _ => false,
                };
                let mut x = xml_expr(
                    XmlExprOp::Parse,
                    None,
                    Vec::new(),
                    vec![e, a_const(Some(Value::Boolean(ws)), -1)],
                    loc,
                );
                if let Node::XmlExpr(x) = &mut x {
                    x.xmloption = opt;
                }
                x
            }
            K::XMLROOT => {
                let e = self.a_expr()?;
                self.expect(T::Ch(','))?;
                self.expect_kw(K::VERSION_P)?;
                let version = if self.kw2(K::NO, K::VALUE_P)? {
                    self.skip()?;
                    self.skip()?;
                    a_const(None, -1)
                } else {
                    self.a_expr()?
                };
                let standalone = if self.eat(T::Ch(','))? {
                    self.expect_kw(K::STANDALONE_P)?;
                    if self.eat_kw(K::YES_P)? {
                        XML_STANDALONE_YES
                    } else {
                        self.expect_kw(K::NO)?;
                        if self.eat_kw(K::VALUE_P)? {
                            XML_STANDALONE_NO_VALUE
                        } else {
                            XML_STANDALONE_NO
                        }
                    }
                } else {
                    XML_STANDALONE_OMITTED
                };
                xml_expr(
                    XmlExprOp::Root,
                    None,
                    Vec::new(),
                    vec![e, version, int_const(standalone, -1)],
                    loc,
                )
            }
            K::XMLSERIALIZE => {
                let xmloption = self.document_or_content()?;
                let expr = self.a_expr()?;
                self.expect_kw(K::AS)?;
                let type_name = self.simple_typename_pub()?;
                let indent = self.eat_kw(K::INDENT)?;
                if !indent {
                    self.kw_then(K::NO, K::INDENT)?;
                }
                Node::XmlSerialize(Box::new(XmlSerialize {
                    xmloption,
                    expr,
                    type_name,
                    indent,
                    location: loc,
                }))
            }
            K::JSON_OBJECT => return self.json_object(loc),
            K::JSON_ARRAY => return self.json_array(loc),
            K::JSON => {
                let expr = self.json_value_expr()?;
                let unique_keys = self.json_key_uniqueness_constraint_opt()?;
                Node::JsonParseExpr(Box::new(JsonParseExpr {
                    expr,
                    output: None,
                    unique_keys,
                    location: loc,
                }))
            }
            K::JSON_SCALAR => Node::JsonScalarExpr(Box::new(JsonScalarExpr {
                expr: self.a_expr()?,
                output: None,
                location: loc,
            })),
            K::JSON_SERIALIZE => {
                let expr = self.json_value_expr()?;
                let output = self.json_returning_clause_opt()?;
                Node::JsonSerializeExpr(Box::new(JsonSerializeExpr {
                    expr,
                    output,
                    location: loc,
                }))
            }
            _ => {
                // JSON_QUERY / JSON_EXISTS / JSON_VALUE
                let context_item = self.json_value_expr()?;
                self.expect(T::Ch(','))?;
                let pathspec = self.a_expr()?;
                let passing = self.json_passing_clause_opt()?;
                let mut f = JsonFuncExpr {
                    op: JsonExprOp::Value,
                    column_name: None,
                    context_item,
                    pathspec,
                    passing,
                    output: None,
                    on_empty: None,
                    on_error: None,
                    wrapper: JsonWrapper::Unspec,
                    quotes: JsonQuotes::Unspec,
                    location: loc,
                };
                match k {
                    K::JSON_EXISTS => {
                        f.op = JsonExprOp::Exists;
                        f.on_error = self.json_on_error_clause_opt()?;
                    }
                    K::JSON_QUERY => {
                        f.op = JsonExprOp::Query;
                        f.output = self.json_returning_clause_opt()?;
                        f.wrapper = self.json_wrapper_behavior()?;
                        f.quotes = self.json_quotes_clause_opt()?;
                        (f.on_empty, f.on_error) = self.json_behavior_clause_opt()?;
                    }
                    _ => {
                        f.output = self.json_returning_clause_opt()?;
                        (f.on_empty, f.on_error) = self.json_behavior_clause_opt()?;
                    }
                }
                Node::JsonFuncExpr(Box::new(f))
            }
        };
        self.expect(T::Ch(')'))?;
        Ok(n)
    }

    /// labeled_expr_list: a_expr [AS ColLabel] (',' ...)*
    fn labeled_expr_list(&mut self) -> Result<Vec<ResTarget>> {
        let mut v = Vec::new();
        loop {
            let location = self.loc()?;
            let val = self.a_expr()?;
            let name = if self.eat_kw(K::AS)? {
                Some(self.col_label()?)
            } else {
                None
            };
            v.push(ResTarget {
                name,
                indirection: Vec::new(),
                val: Some(val),
                location,
            });
            if !self.eat(T::Ch(','))? {
                return Ok(v);
            }
        }
    }

    /// document_or_content
    fn document_or_content(&mut self) -> Result<XmlOptionType> {
        if self.eat_kw(K::DOCUMENT_P)? {
            return Ok(XmlOptionType::Document);
        }
        self.expect_kw(K::CONTENT_P)?;
        Ok(XmlOptionType::Content)
    }

    /// xml_passing_mech: BY REF | BY VALUE
    fn opt_xml_passing_mech(&mut self) -> Result<()> {
        if self.eat_kw(K::BY)? && !self.eat_kw(K::REF_P)? {
            self.expect_kw(K::VALUE_P)?;
        }
        Ok(())
    }

    /// xmlexists_argument: PASSING [mech] c_expr [mech]
    fn xmlexists_argument(&mut self) -> Result<Node> {
        self.expect_kw(K::PASSING)?;
        self.opt_xml_passing_mech()?;
        let e = self.c_expr()?;
        self.opt_xml_passing_mech()?;
        Ok(e)
    }

    /// xmltable
    pub(crate) fn xmltable(&mut self) -> Result<RangeTableFunc> {
        let location = self.expect_kw(K::XMLTABLE)?;
        self.expect(T::Ch('('))?;
        let mut namespaces = Vec::new();
        if self.kw(K::XMLNAMESPACES)? {
            self.skip()?;
            self.expect(T::Ch('('))?;
            loop {
                let location = self.loc()?;
                let (name, val) = if self.eat_kw(K::DEFAULT)? {
                    (None, self.b_expr()?)
                } else {
                    let v = self.b_expr()?;
                    self.expect_kw(K::AS)?;
                    (Some(self.col_label()?), v)
                };
                namespaces.push(ResTarget {
                    name,
                    indirection: Vec::new(),
                    val: Some(val),
                    location,
                });
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
            self.expect(T::Ch(','))?;
        }
        let rowexpr = self.c_expr()?;
        let docexpr = self.xmlexists_argument()?;
        self.expect_kw(K::COLUMNS)?;
        let mut columns = Vec::new();
        loop {
            columns.push(self.xmltable_column_el()?);
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect(T::Ch(')'))?;
        Ok(RangeTableFunc {
            lateral: false,
            docexpr,
            rowexpr,
            namespaces,
            columns,
            alias: None,
            location,
        })
    }

    /// xmltable_column_el
    fn xmltable_column_el(&mut self) -> Result<RangeTableFuncCol> {
        let (colname, location) = self.col_id_loc()?;
        let mut fc = RangeTableFuncCol {
            colname,
            location,
            ..RangeTableFuncCol::default()
        };
        if self.kw(K::FOR)? {
            self.skip()?;
            self.expect_kw(K::ORDINALITY)?;
            fc.for_ordinality = true;
            return Ok(fc);
        }
        fc.type_name = Some(self.typename()?);
        let mut opts = Vec::new();
        loop {
            let loc = self.loc()?;
            let (name, arg) = match self.tok()? {
                T::Ident => {
                    let n = name_text(self.next()?);
                    if n == "__pg__is_not_null" {
                        self.b_expr()?;
                        return Err(errors::error!(
                            sqlstate::SYNTAX_ERROR,
                            "option name \"%s\" cannot be used in XMLTABLE",
                            n
                        )
                        .position(self.pos(loc)));
                    }
                    (n, self.b_expr()?)
                }
                T::Kw(K::DEFAULT) => {
                    self.skip()?;
                    ("default".to_owned(), self.b_expr()?)
                }
                T::Kw(K::NOT) => {
                    self.skip()?;
                    self.expect_kw(K::NULL_P)?;
                    ("__pg__is_not_null".to_owned(), Node::Boolean(true))
                }
                T::Kw(K::NULL_P) => {
                    self.skip()?;
                    ("__pg__is_not_null".to_owned(), Node::Boolean(false))
                }
                T::Kw(K::PATH) => {
                    self.skip()?;
                    ("path".to_owned(), self.b_expr()?)
                }
                _ => break,
            };
            opts.push(defelem(&name, Some(arg), loc));
        }
        let mut nullability_seen = false;
        for d in opts {
            let dup = |p: &Self, m: &'static str| {
                Err(errmsg(sqlstate::SYNTAX_ERROR, m, Vec::new()).position(p.pos(d.location)))
            };
            match d.defname.as_str() {
                "default" => {
                    if fc.coldefexpr.is_some() {
                        return dup(self, "only one DEFAULT value is allowed");
                    }
                    fc.coldefexpr = d.arg;
                }
                "path" => {
                    if fc.colexpr.is_some() {
                        return dup(self, "only one PATH value per column is allowed");
                    }
                    fc.colexpr = d.arg;
                }
                "__pg__is_not_null" => {
                    if nullability_seen {
                        return Err(errors::error!(
                            sqlstate::SYNTAX_ERROR,
                            "conflicting or redundant NULL / NOT NULL declarations for column \"%s\"",
                            fc.colname.clone()
                        )
                        .position(self.pos(d.location)));
                    }
                    fc.is_not_null = d.arg == Some(Node::Boolean(true));
                    nullability_seen = true;
                }
                _ => {
                    return Err(errors::error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized column option \"%s\"",
                        d.defname.clone()
                    )
                    .position(self.pos(d.location)));
                }
            }
        }
        Ok(fc)
    }

    // ---- SQL/JSON ----

    /// json_format_clause_opt
    fn json_format_clause_opt(&mut self) -> Result<JsonFormat> {
        if self.tok()? != T::FormatLa {
            return Ok(default_format());
        }
        let location = self.skip()?;
        self.expect_kw(K::JSON)?;
        let mut encoding = JsonEncoding::Default;
        if self.eat_kw(K::ENCODING)? {
            let (name, nloc) = self.col_id_loc()?;
            encoding = match name.to_ascii_lowercase().as_str() {
                "utf8" => JsonEncoding::Utf8,
                "utf16" => JsonEncoding::Utf16,
                "utf32" => JsonEncoding::Utf32,
                _ => {
                    return Err(errors::error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unrecognized JSON encoding: %s",
                        name
                    )
                    .position(self.pos(nloc)));
                }
            };
        }
        Ok(JsonFormat {
            format_type: JsonFormatType::Json,
            encoding,
            location,
        })
    }

    /// json_value_expr: a_expr json_format_clause_opt
    fn json_value_expr(&mut self) -> Result<JsonValueExpr> {
        let raw_expr = self.a_expr()?;
        let format = self.json_format_clause_opt()?;
        Ok(JsonValueExpr { raw_expr, format })
    }

    /// json_returning_clause_opt
    fn json_returning_clause_opt(&mut self) -> Result<Option<JsonOutput>> {
        if !self.eat_kw(K::RETURNING)? {
            return Ok(None);
        }
        let type_name = self.typename()?;
        let format = self.json_format_clause_opt()?;
        Ok(Some(JsonOutput { type_name, format }))
    }

    /// json_key_uniqueness_constraint_opt
    fn json_key_uniqueness_constraint_opt(&mut self) -> Result<bool> {
        match self.tok()? {
            T::Kw(k @ (K::WITH | K::WITHOUT)) => {
                self.skip()?;
                self.expect_kw(K::UNIQUE)?;
                self.eat_kw(K::KEYS)?;
                Ok(k == K::WITH)
            }
            _ => Ok(false),
        }
    }

    /// json_object/array_constructor_null_clause_opt (None if absent).
    fn json_null_clause_opt(&mut self) -> Result<Option<bool>> {
        let absent = match self.tok()? {
            T::Kw(K::NULL_P) => false,
            T::Kw(K::ABSENT) => true,
            _ => return Ok(None),
        };
        self.skip()?;
        self.expect_kw(K::ON)?;
        self.expect_kw(K::NULL_P)?;
        Ok(Some(absent))
    }

    /// json_name_and_value: c_expr VALUE json_value_expr | a_expr ':' json_value_expr
    fn json_name_and_value(&mut self) -> Result<JsonKeyValue> {
        let key = self.json_key()?;
        if !self.eat_kw(K::VALUE_P)? {
            self.expect(T::Ch(':'))?;
        }
        let value = self.json_value_expr()?;
        Ok(JsonKeyValue { key, value })
    }

    /// The key of json_name_and_value: a c_expr if VALUE follows, else an a_expr.
    fn json_key(&mut self) -> Result<Node> {
        if expr::starts_c_expr(self.tok()?) {
            let c = self.c_expr()?;
            if self.kw(K::VALUE_P)? {
                return Ok(c);
            }
            return self.a_expr_from(c);
        }
        self.a_expr()
    }

    /// JSON_OBJECT '(' ... ')', after the keyword.
    fn json_object(&mut self, loc: Loc) -> Result<Node> {
        let ctor = |exprs, absent_on_null, unique, output| {
            Node::JsonObjectConstructor(Box::new(JsonObjectConstructor {
                exprs,
                output,
                absent_on_null,
                unique,
                location: loc,
            }))
        };
        if matches!(self.tok()?, T::Ch(')') | T::Kw(K::RETURNING)) {
            let output = self.json_returning_clause_opt()?;
            self.expect(T::Ch(')'))?;
            return Ok(ctor(Vec::new(), false, false, output));
        }
        // func_arg_list (a plain call) or json_name_and_value_list.
        let first_named = is_type_function_name(self.tok()?)
            && matches!(self.tok_n(1)?, T::ColonEquals | T::EqualsGreater);
        let first = if first_named {
            None
        } else {
            let key = self.json_key()?;
            if matches!(self.tok()?, T::Kw(K::VALUE_P) | T::Ch(':')) {
                self.skip()?;
                let value = self.json_value_expr()?;
                Some(JsonKeyValue { key, value })
            } else {
                // A plain function call: json_object(args)
                let mut args = vec![key];
                while self.eat(T::Ch(','))? {
                    args.push(self.func_arg_expr_pub()?);
                }
                self.expect(T::Ch(')'))?;
                return Ok(Node::FuncCall(Box::new(func_call(
                    expr::system_name("json_object"),
                    args,
                    CoercionForm::ExplicitCall,
                    loc,
                ))));
            }
        };
        let Some(first) = first else {
            let mut args = vec![self.func_arg_expr_pub()?];
            while self.eat(T::Ch(','))? {
                args.push(self.func_arg_expr_pub()?);
            }
            self.expect(T::Ch(')'))?;
            return Ok(Node::FuncCall(Box::new(func_call(
                expr::system_name("json_object"),
                args,
                CoercionForm::ExplicitCall,
                loc,
            ))));
        };
        let mut exprs = vec![first];
        while self.eat(T::Ch(','))? {
            exprs.push(self.json_name_and_value()?);
        }
        let absent = self.json_null_clause_opt()?.unwrap_or(false);
        let unique = self.json_key_uniqueness_constraint_opt()?;
        let output = self.json_returning_clause_opt()?;
        self.expect(T::Ch(')'))?;
        Ok(ctor(exprs, absent, unique, output))
    }

    /// JSON_ARRAY '(' ... ')', after the keyword.
    fn json_array(&mut self, loc: Loc) -> Result<Node> {
        if matches!(self.tok()?, T::Ch(')') | T::Kw(K::RETURNING)) {
            let output = self.json_returning_clause_opt()?;
            self.expect(T::Ch(')'))?;
            return Ok(Node::JsonArrayConstructor(Box::new(JsonArrayConstructor {
                exprs: Vec::new(),
                output,
                absent_on_null: true,
                location: loc,
            })));
        }
        if self.select_start()? {
            let query = self.select_stmt()?;
            let format = self.json_format_clause_opt()?;
            let output = self.json_returning_clause_opt()?;
            self.expect(T::Ch(')'))?;
            return Ok(Node::JsonArrayQueryConstructor(Box::new(
                JsonArrayQueryConstructor {
                    query,
                    output,
                    format,
                    absent_on_null: true,
                    location: loc,
                },
            )));
        }
        let mut exprs = vec![self.json_value_expr()?];
        while self.eat(T::Ch(','))? {
            exprs.push(self.json_value_expr()?);
        }
        let absent_on_null = self.json_null_clause_opt()?.unwrap_or(true);
        let output = self.json_returning_clause_opt()?;
        self.expect(T::Ch(')'))?;
        Ok(Node::JsonArrayConstructor(Box::new(JsonArrayConstructor {
            exprs,
            output,
            absent_on_null,
            location: loc,
        })))
    }

    /// json_passing_clause_opt
    fn json_passing_clause_opt(&mut self) -> Result<Vec<JsonArgument>> {
        let mut v = Vec::new();
        if self.eat_kw(K::PASSING)? {
            loop {
                let val = self.json_value_expr()?;
                self.expect_kw(K::AS)?;
                let name = self.col_label()?;
                v.push(JsonArgument { val, name });
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
        }
        Ok(v)
    }

    /// json_wrapper_behavior
    fn json_wrapper_behavior(&mut self) -> Result<JsonWrapper> {
        match self.tok()? {
            T::Kw(K::WITHOUT) => {
                self.skip()?;
                self.eat_kw(K::ARRAY)?;
                self.expect_kw(K::WRAPPER)?;
                Ok(JsonWrapper::None)
            }
            T::Kw(K::WITH) => {
                self.skip()?;
                let w = match self.tok()? {
                    T::Kw(K::CONDITIONAL) => {
                        self.skip()?;
                        JsonWrapper::Conditional
                    }
                    T::Kw(K::UNCONDITIONAL) => {
                        self.skip()?;
                        JsonWrapper::Unconditional
                    }
                    _ => JsonWrapper::Unconditional,
                };
                self.eat_kw(K::ARRAY)?;
                self.expect_kw(K::WRAPPER)?;
                Ok(w)
            }
            _ => Ok(JsonWrapper::Unspec),
        }
    }

    /// json_quotes_clause_opt
    fn json_quotes_clause_opt(&mut self) -> Result<JsonQuotes> {
        let q = match self.tok()? {
            T::Kw(K::KEEP) => JsonQuotes::Keep,
            T::Kw(K::OMIT) => JsonQuotes::Omit,
            _ => return Ok(JsonQuotes::Unspec),
        };
        self.skip()?;
        self.expect_kw(K::QUOTES)?;
        if self.eat_kw(K::ON)? {
            self.expect_kw(K::SCALAR)?;
            self.expect_kw(K::STRING_P)?;
        }
        Ok(q)
    }

    /// json_behavior, if one starts here.
    fn json_behavior(&mut self) -> Result<Option<JsonBehavior>> {
        use JsonBehaviorType as B;
        let location = self.loc()?;
        let btype = match self.tok()? {
            T::Kw(K::DEFAULT) => {
                self.skip()?;
                let e = self.a_expr()?;
                return Ok(Some(JsonBehavior {
                    btype: B::Default,
                    expr: Some(e),
                    coerce: false,
                    location,
                }));
            }
            T::Kw(K::ERROR_P) => B::Error,
            T::Kw(K::NULL_P) => B::Null,
            T::Kw(K::TRUE_P) => B::True,
            T::Kw(K::FALSE_P) => B::False,
            T::Kw(K::UNKNOWN) => B::Unknown,
            T::Kw(K::EMPTY_P) => {
                self.skip()?;
                let b = if self.eat_kw(K::OBJECT_P)? {
                    B::EmptyObject
                } else {
                    self.eat_kw(K::ARRAY)?;
                    B::EmptyArray
                };
                return Ok(Some(JsonBehavior {
                    btype: b,
                    expr: None,
                    coerce: false,
                    location,
                }));
            }
            _ => return Ok(None),
        };
        self.skip()?;
        Ok(Some(JsonBehavior {
            btype,
            expr: None,
            coerce: false,
            location,
        }))
    }

    /// json_behavior_clause_opt: (on_empty, on_error)
    fn json_behavior_clause_opt(&mut self) -> Result<(Option<JsonBehavior>, Option<JsonBehavior>)> {
        let Some(b) = self.json_behavior()? else {
            return Ok((None, None));
        };
        self.expect_kw(K::ON)?;
        if self.eat_kw(K::ERROR_P)? {
            return Ok((None, Some(b)));
        }
        self.expect_kw(K::EMPTY_P)?;
        let Some(e) = self.json_behavior()? else {
            return Ok((Some(b), None));
        };
        self.expect_kw(K::ON)?;
        self.expect_kw(K::ERROR_P)?;
        Ok((Some(b), Some(e)))
    }

    /// json_on_error_clause_opt
    fn json_on_error_clause_opt(&mut self) -> Result<Option<JsonBehavior>> {
        let Some(b) = self.json_behavior()? else {
            return Ok(None);
        };
        self.expect_kw(K::ON)?;
        self.expect_kw(K::ERROR_P)?;
        Ok(Some(b))
    }

    /// json_aggregate_func, at JSON_OBJECTAGG / JSON_ARRAYAGG.
    pub(crate) fn json_aggregate_func(&mut self) -> Result<Node> {
        let object = self.tok()? == T::Kw(K::JSON_OBJECTAGG);
        let location = self.skip()?;
        self.expect(T::Ch('('))?;
        let n = if object {
            let arg = self.json_name_and_value()?;
            let absent_on_null = self.json_null_clause_opt()?.unwrap_or(false);
            let unique = self.json_key_uniqueness_constraint_opt()?;
            let output = self.json_returning_clause_opt()?;
            Node::JsonObjectAgg(Box::new(JsonObjectAgg {
                constructor: JsonAggConstructor {
                    output,
                    agg_filter: None,
                    agg_order: Vec::new(),
                    over: None,
                    location,
                },
                arg,
                absent_on_null,
                unique,
            }))
        } else {
            let arg = self.json_value_expr()?;
            let agg_order = if self.kw(K::ORDER)? {
                self.sort_clause()?
            } else {
                Vec::new()
            };
            let absent_on_null = self.json_null_clause_opt()?.unwrap_or(true);
            let output = self.json_returning_clause_opt()?;
            Node::JsonArrayAgg(Box::new(JsonArrayAgg {
                constructor: JsonAggConstructor {
                    output,
                    agg_filter: None,
                    agg_order,
                    over: None,
                    location,
                },
                arg,
                absent_on_null,
            }))
        };
        self.expect(T::Ch(')'))?;
        Ok(n)
    }

    /// `json_aggregate_func filter_clause over_clause` in c_expr.
    pub(crate) fn json_aggregate_expr(&mut self) -> Result<Node> {
        let mut n = self.json_aggregate_func()?;
        let filter = self.filter_clause()?;
        let over = self.over_clause()?;
        match &mut n {
            Node::JsonObjectAgg(a) => {
                a.constructor.agg_filter = filter;
                a.constructor.over = over;
            }
            Node::JsonArrayAgg(a) => {
                a.constructor.agg_filter = filter;
                a.constructor.over = over;
            }
            _ => {}
        }
        Ok(n)
    }

    /// json_table
    pub(crate) fn json_table(&mut self) -> Result<JsonTable> {
        let location = self.expect_kw(K::JSON_TABLE)?;
        self.expect(T::Ch('('))?;
        let context_item = self.json_value_expr()?;
        self.expect(T::Ch(','))?;
        let ploc = self.loc()?;
        let path = self.a_expr()?;
        let (name, name_location) = if self.kw(K::AS)? {
            let l = self.skip()?;
            (Some(self.col_id()?), l)
        } else {
            (None, -1)
        };
        let passing = self.json_passing_clause_opt()?;
        self.expect_kw(K::COLUMNS)?;
        let columns = self.json_table_columns()?;
        let on_error = self.json_on_error_clause_opt()?;
        self.expect(T::Ch(')'))?;
        let Node::AConst(AConst {
            val: Some(Value::String(s)),
            ..
        }) = path
        else {
            return Err(errors::error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "only string constants are supported in JSON_TABLE path specification"
            )
            .position(self.pos(ploc)));
        };
        Ok(JsonTable {
            context_item,
            pathspec: JsonTablePathSpec {
                string: string_const(s, ploc),
                name,
                name_location,
                location: ploc,
            },
            passing,
            columns,
            on_error,
            alias: None,
            lateral: false,
            location,
        })
    }

    /// '(' json_table_column_definition_list ')'
    fn json_table_columns(&mut self) -> Result<Vec<JsonTableColumn>> {
        self.expect(T::Ch('('))?;
        let mut v = Vec::new();
        loop {
            v.push(self.json_table_column()?);
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// json_table_column_path_clause_opt
    fn json_table_path_opt(&mut self) -> Result<Option<JsonTablePathSpec>> {
        if !self.eat_kw(K::PATH)? {
            return Ok(None);
        }
        let (s, l) = self.sconst()?;
        Ok(Some(JsonTablePathSpec {
            string: string_const(s, l),
            name: None,
            name_location: -1,
            location: l,
        }))
    }

    /// json_table_column_definition
    fn json_table_column(&mut self) -> Result<JsonTableColumn> {
        let location = self.loc()?;
        let mut c = JsonTableColumn {
            coltype: JsonTableColumnType::Regular,
            name: None,
            type_name: None,
            pathspec: None,
            format: None,
            wrapper: JsonWrapper::Unspec,
            quotes: JsonQuotes::Unspec,
            columns: Vec::new(),
            on_empty: None,
            on_error: None,
            location,
        };
        if self.kw(K::NESTED)? && matches!(self.tok_n(1)?, T::SConst | T::Kw(K::PATH)) {
            self.skip()?;
            self.eat_kw(K::PATH)?;
            let (s, l) = self.sconst()?;
            let (name, nl) = if self.eat_kw(K::AS)? {
                let (n, nl) = self.col_id_loc()?;
                (Some(n), nl)
            } else {
                (None, -1)
            };
            c.coltype = JsonTableColumnType::Nested;
            c.pathspec = Some(JsonTablePathSpec {
                string: string_const(s, l),
                name,
                name_location: nl,
                location: l,
            });
            self.expect_kw(K::COLUMNS)?;
            c.columns = self.json_table_columns()?;
            return Ok(c);
        }
        c.name = Some(self.col_id()?);
        if self.kw(K::FOR)? {
            self.skip()?;
            self.expect_kw(K::ORDINALITY)?;
            c.coltype = JsonTableColumnType::ForOrdinality;
            return Ok(c);
        }
        c.type_name = Some(self.typename()?);
        if self.eat_kw(K::EXISTS)? {
            c.coltype = JsonTableColumnType::Exists;
            c.format = Some(default_format());
            c.wrapper = JsonWrapper::None;
            c.pathspec = self.json_table_path_opt()?;
            c.on_error = self.json_on_error_clause_opt()?;
            return Ok(c);
        }
        if self.tok()? == T::FormatLa {
            c.coltype = JsonTableColumnType::Formatted;
            c.format = Some(self.json_format_clause_opt()?);
        } else {
            c.format = Some(default_format());
        }
        c.pathspec = self.json_table_path_opt()?;
        c.wrapper = self.json_wrapper_behavior()?;
        c.quotes = self.json_quotes_clause_opt()?;
        (c.on_empty, c.on_error) = self.json_behavior_clause_opt()?;
        Ok(c)
    }
}
