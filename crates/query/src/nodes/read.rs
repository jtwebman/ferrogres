//! `stringToNode` for expressions: src/backend/nodes/read.c (`pg_strtok`,
//! `nodeRead`) and readfuncs.c / the generated `readfuncs.funcs.c` (field
//! order). Stricter than upstream: field names are checked, and fields
//! whose meaning we don't keep must have their default value. Fields that
//! don't change what a tree means (`varnosyn`, permission info) are
//! skipped.

use super::*;
use errors::{PgError, Result, error, sqlstate};

/// `stringToNode` of one expression.
pub fn string_to_node(s: &str) -> Result<Expr> {
    let mut r = Reader {
        s,
        pos: 0,
        nothing: false,
        joins: Vec::new(),
    };
    let e = r.node()?.ok_or_else(|| r.bad())?;
    r.end()?;
    Ok(e)
}

/// `stringToNode` of a list of expressions (`pg_proc.proargdefaults`).
pub fn string_to_list(s: &str) -> Result<Vec<Expr>> {
    let mut r = Reader {
        s,
        pos: 0,
        nothing: false,
        joins: Vec::new(),
    };
    let l = r.list(Reader::expr)?;
    r.end()?;
    Ok(l)
}

/// `stringToNode` of `pg_class.relpartbound`.
pub fn string_to_partbound(s: &str) -> Result<PartitionBoundSpec> {
    let mut r = Reader {
        s,
        pos: 0,
        nothing: false,
        joins: Vec::new(),
    };
    r.expect("{")?;
    r.expect("PARTITIONBOUNDSPEC")?;
    let strategy = r.field("strategy")?.bytes().next().unwrap_or(0);
    let is_default = r.boolean("is_default")?;
    let modulus = r.int("modulus")?;
    let remainder = r.int("remainder")?;
    fn konst(r: &mut Reader) -> Result<Const> {
        match r.expr()? {
            Expr::Const(c) => Ok(c),
            _ => Err(r.bad()),
        }
    }
    fn datum(r: &mut Reader) -> Result<PartitionRangeDatum> {
        r.expect("{")?;
        r.expect("PARTITIONRANGEDATUM")?;
        let kind = r.int("kind")?;
        let value = match r.node_field("value")? {
            Some(Expr::Const(c)) => Some(c),
            None => None,
            Some(_) => return Err(r.bad()),
        };
        let location = r.location()?;
        r.expect("}")?;
        Ok(PartitionRangeDatum {
            kind,
            value,
            location,
        })
    }
    let listdatums = r.list_field("listdatums", konst)?;
    let lowerdatums = r.list_field("lowerdatums", datum)?;
    let upperdatums = r.list_field("upperdatums", datum)?;
    let location = r.location()?;
    r.expect("}")?;
    r.end()?;
    Ok(PartitionBoundSpec {
        strategy,
        is_default,
        modulus,
        remainder,
        listdatums,
        lowerdatums,
        upperdatums,
        location,
    })
}

struct Reader<'a> {
    s: &'a str,
    pos: usize,
    /// The last Query read was a rule's NOTHING action (`CMD_NOTHING`).
    nothing: bool,
    /// `joinmergedcols`, `joinleftcols` and `joinrightcols` of the join
    /// entries of the query being read, in range table order.
    joins: Vec<(usize, Vec<usize>, Vec<usize>)>,
}

fn coercion_form(v: i32) -> Option<CoercionForm> {
    Some(match v {
        0 => CoercionForm::ExplicitCall,
        1 => CoercionForm::ExplicitCast,
        2 => CoercionForm::ImplicitCast,
        3 => CoercionForm::SqlSyntax,
        _ => return None,
    })
}

fn sql_value_function_op(v: i32) -> Option<SqlValueFunctionOp> {
    use SqlValueFunctionOp::*;
    [
        CurrentDate,
        CurrentTime,
        CurrentTimeN,
        CurrentTimestamp,
        CurrentTimestampN,
        Localtime,
        LocaltimeN,
        Localtimestamp,
        LocaltimestampN,
        CurrentRole,
        CurrentUser,
        User,
        SessionUser,
        CurrentCatalog,
        CurrentSchema,
    ]
    .get(usize::try_from(v).ok()?)
    .copied()
}

impl<'a> Reader<'a> {
    /// `badly formatted node string` at the current position.
    fn bad(&self) -> PgError {
        let rest = self.s.get(self.pos.saturating_sub(1)..).unwrap_or("");
        error!(
            sqlstate::INTERNAL_ERROR,
            "badly formatted node string \"%.32s\"...", rest
        )
    }

    /// `pg_strtok`: the next token, `None` at the end. `<>` comes back as is.
    fn token(&mut self) -> Option<&'a str> {
        let b = self.s.as_bytes();
        while self.pos < b.len() && matches!(b[self.pos], b' ' | b'\n' | b'\t') {
            self.pos += 1;
        }
        if self.pos >= b.len() {
            return None;
        }
        let start = self.pos;
        if matches!(b[self.pos], b'(' | b')' | b'{' | b'}') {
            self.pos += 1;
        } else {
            while self.pos < b.len()
                && !matches!(
                    b[self.pos],
                    b' ' | b'\n' | b'\t' | b'(' | b')' | b'{' | b'}'
                )
            {
                self.pos += if b[self.pos] == b'\\' && self.pos + 1 < b.len() {
                    2
                } else {
                    1
                };
            }
        }
        Some(&self.s[start..self.pos])
    }

    fn peek(&mut self) -> Option<&'a str> {
        let save = self.pos;
        let t = self.token();
        self.pos = save;
        t
    }

    fn expect(&mut self, want: &str) -> Result<()> {
        match self.token() {
            Some(t) if t == want => Ok(()),
            _ => Err(self.bad()),
        }
    }

    fn end(&mut self) -> Result<()> {
        match self.token() {
            None => Ok(()),
            Some(_) => Err(self.bad()),
        }
    }

    /// `:name value`: the value token.
    fn field(&mut self, name: &str) -> Result<&'a str> {
        match self.token() {
            Some(t) if t.strip_prefix(':') == Some(name) => {}
            _ => return Err(self.bad()),
        }
        self.token().ok_or_else(|| self.bad())
    }

    fn num<T: std::str::FromStr>(&mut self, name: &str) -> Result<T> {
        let t = self.field(name)?;
        t.parse().map_err(|_| self.bad())
    }

    fn oid(&mut self, name: &str) -> Result<Oid> {
        self.num(name)
    }

    fn int(&mut self, name: &str) -> Result<i32> {
        self.num(name)
    }

    /// A non-NULL string field (`debackslash`).
    fn string(&mut self, name: &str) -> Result<String> {
        let t = self.field(name)?;
        if t == "\"\"" {
            return Ok(String::new());
        }
        let mut out = String::new();
        let mut esc = false;
        for c in t.chars() {
            if c == '\\' && !esc {
                esc = true;
            } else {
                out.push(c);
                esc = false;
            }
        }
        Ok(out)
    }

    fn boolean(&mut self, name: &str) -> Result<bool> {
        match self.field(name)? {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(self.bad()),
        }
    }

    /// A field we don't keep: it must hold `want`.
    fn fixed(&mut self, name: &str, want: &str) -> Result<()> {
        if self.field(name)? == want {
            Ok(())
        } else {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "node field %s other than %s is not supported yet", name, want
            ))
        }
    }

    fn location(&mut self) -> Result<Loc> {
        Ok(Loc(self.int("location")?))
    }

    /// `:name {JSONFORMAT ...}`.
    fn json_format(&mut self, name: &str) -> Result<parser::ast::JsonFormat> {
        match self.token() {
            Some(t) if t.strip_prefix(':') == Some(name) => {}
            _ => return Err(self.bad()),
        }
        self.json_format_body()
    }

    fn json_format_body(&mut self) -> Result<parser::ast::JsonFormat> {
        use parser::ast::{JsonEncoding as E, JsonFormatType as F};
        self.expect("{")?;
        self.expect("JSONFORMAT")?;
        let format_type = match self.int("format_type")? {
            0 => F::Default,
            1 => F::Json,
            _ => F::Jsonb,
        };
        let encoding = match self.int("encoding")? {
            0 => E::Default,
            1 => E::Utf8,
            2 => E::Utf16,
            _ => E::Utf32,
        };
        self.int("location")?;
        self.expect("}")?;
        Ok(parser::ast::JsonFormat {
            format_type,
            encoding,
            location: -1,
        })
    }

    fn coercion_form(&mut self, name: &str) -> Result<CoercionForm> {
        let v = self.int(name)?;
        coercion_form(v).ok_or_else(|| self.bad())
    }

    /// `:name` followed by a node (or `<>`).
    fn node_field(&mut self, name: &str) -> Result<Option<Expr>> {
        match self.token() {
            Some(t) if t.strip_prefix(':') == Some(name) => self.node(),
            _ => Err(self.bad()),
        }
    }

    fn expr_field(&mut self, name: &str) -> Result<Box<Expr>> {
        let e = self.node_field(name)?.ok_or_else(|| self.bad())?;
        Ok(Box::new(e))
    }

    /// `:name` followed by a list of nodes.
    fn list_field<T>(&mut self, name: &str, f: fn(&mut Reader<'a>) -> Result<T>) -> Result<Vec<T>> {
        match self.token() {
            Some(t) if t.strip_prefix(':') == Some(name) => self.list(f),
            _ => Err(self.bad()),
        }
    }

    /// A list of nodes: `<>` (NIL) or `( {..} {..} )`.
    fn list<T>(&mut self, f: fn(&mut Reader<'a>) -> Result<T>) -> Result<Vec<T>> {
        match self.token() {
            Some("<>") => return Ok(Vec::new()),
            Some("(") => {}
            _ => return Err(self.bad()),
        }
        let mut out = Vec::new();
        while self.peek() != Some(")") {
            out.push(f(self)?);
        }
        self.expect(")")?;
        Ok(out)
    }

    /// A node that must be there.
    fn expr(&mut self) -> Result<Expr> {
        self.node()?.ok_or_else(|| self.bad())
    }

    /// `nodeRead` of `{NAME ...}` or `<>`.
    fn node(&mut self) -> Result<Option<Expr>> {
        match self.token() {
            Some("<>") => return Ok(None),
            Some("{") => {}
            _ => return Err(self.bad()),
        }
        let name = self.token().ok_or_else(|| self.bad())?;
        let e = self.parse_node(name)?;
        self.expect("}")?;
        Ok(Some(e))
    }

    fn case_when(&mut self) -> Result<CaseWhen> {
        self.expect("{")?;
        self.expect("CASEWHEN")?;
        let w = CaseWhen {
            expr: *self.expr_field("expr")?,
            result: *self.expr_field("result")?,
            location: self.location()?,
        };
        self.expect("}")?;
        Ok(w)
    }

    /// `parseNodeString`: the fields of node `name`, up to its `}`.
    fn parse_node(&mut self, name: &str) -> Result<Expr> {
        Ok(match name {
            "VAR" => {
                let varno: usize = self.num("varno")?;
                let varattno: i16 = self.num("varattno")?;
                let vartype = self.oid("vartype")?;
                let vartypmod = self.int("vartypmod")?;
                let varcollid = self.oid("varcollid")?;
                self.expect(":varnullingrels")?;
                let nulling = self.bitmapset()?;
                let varnullingrels = NullingRels(nulling.into_iter().map(|r| r as usize).collect());
                let varlevelsup = self.num("varlevelsup")?;
                let varreturningtype = match self.num::<u8>("varreturningtype")? {
                    0 => ReturningType::Default,
                    1 => ReturningType::Old,
                    _ => ReturningType::New,
                };
                let synno: i32 = self.int("varnosyn")?;
                let synatt: i32 = self.int("varattnosyn")?;
                // Only a referent other than the Var itself is kept (what
                // `out.rs` writes for a flattened join column).
                let varsyn = if synno > 0 && (synno as usize, synatt) != (varno, varattno as i32) {
                    Syn(synno as usize, synatt as i16, 0)
                } else {
                    Syn::default()
                };
                Expr::Var(Var {
                    varsyn,
                    varnullingrels,
                    varno,
                    varattno,
                    vartype,
                    vartypmod,
                    varcollid,
                    varlevelsup,
                    varreturningtype,
                    location: self.location()?,
                })
            }
            "CONST" => {
                let consttype = self.oid("consttype")?;
                let consttypmod = self.int("consttypmod")?;
                let constcollid = self.oid("constcollid")?;
                let constlen: i16 = self.num("constlen")?;
                let byval = self.boolean("constbyval")?;
                let isnull = self.boolean("constisnull")?;
                let location = self.location()?;
                self.expect(":constvalue")?;
                let value = if isnull {
                    self.expect("<>")?;
                    if byval != matches!(constlen, 1 | 2 | 4 | 8) {
                        return Err(self.bad());
                    }
                    None
                } else {
                    Some(self.datum(constlen, byval)?)
                };
                Expr::Const(Const {
                    consttype,
                    consttypmod,
                    constcollid,
                    constlen,
                    value,
                    location,
                })
            }
            "FUNCEXPR" => Expr::Func(FuncExpr {
                funcid: self.oid("funcid")?,
                funcresulttype: self.oid("funcresulttype")?,
                funcretset: self.boolean("funcretset")?,
                funcvariadic: self.boolean("funcvariadic")?,
                funcformat: self.coercion_form("funcformat")?,
                funccollid: self.oid("funccollid")?,
                inputcollid: self.oid("inputcollid")?,
                args: self.list_field("args", Reader::expr)?,
                location: self.location()?,
                syn: self.coalesce_syn()?,
            }),
            "NAMEDARGEXPR" => Expr::NamedArg(Box::new(NamedArgExpr {
                arg: *self.expr_field("arg")?,
                name: self.string("name")?,
                argnumber: self.int("argnumber")?,
                location: self.location()?,
            })),
            "OPEXPR" | "DISTINCTEXPR" | "NULLIFEXPR" => Expr::Op(OpExpr {
                kind: match name {
                    "OPEXPR" => OpKind::Op,
                    "DISTINCTEXPR" => OpKind::Distinct,
                    _ => OpKind::NullIf,
                },
                opno: self.oid("opno")?,
                opfuncid: self.oid("opfuncid")?,
                opresulttype: self.oid("opresulttype")?,
                opretset: self.boolean("opretset")?,
                opcollid: self.oid("opcollid")?,
                inputcollid: self.oid("inputcollid")?,
                args: self.list_field("args", Reader::expr)?,
                location: self.location()?,
            }),
            "SCALARARRAYOPEXPR" => {
                let opno = self.oid("opno")?;
                let opfuncid = self.oid("opfuncid")?;
                self.fixed("hashfuncid", "0")?;
                self.fixed("negfuncid", "0")?;
                Expr::ScalarArrayOp(ScalarArrayOpExpr {
                    opno,
                    opfuncid,
                    use_or: self.boolean("useOr")?,
                    inputcollid: self.oid("inputcollid")?,
                    args: self.list_field("args", Reader::expr)?,
                    location: self.location()?,
                })
            }
            "BOOLEXPR" => Expr::Bool(BoolExpr {
                boolop: match self.field("boolop")? {
                    "and" => BoolExprType::And,
                    "or" => BoolExprType::Or,
                    "not" => BoolExprType::Not,
                    _ => return Err(self.bad()),
                },
                args: self.list_field("args", Reader::expr)?,
                location: self.location()?,
            }),
            "RELABELTYPE" => Expr::Relabel(RelabelType {
                arg: self.expr_field("arg")?,
                resulttype: self.oid("resulttype")?,
                resulttypmod: self.int("resulttypmod")?,
                resultcollid: self.oid("resultcollid")?,
                relabelformat: self.coercion_form("relabelformat")?,
                location: self.location()?,
            }),
            "RETURNINGEXPR" => Expr::Returning(Box::new(ReturningExpr {
                retlevelsup: self.num("retlevelsup")?,
                retold: self.boolean("retold")?,
                retexpr: *self.expr_field("retexpr")?,
            })),
            "COLLATEEXPR" => Expr::Collate(CollateExpr {
                arg: self.expr_field("arg")?,
                coll_oid: self.oid("collOid")?,
                location: self.location()?,
            }),
            "COERCEVIAIO" => Expr::CoerceViaIO(CoerceViaIO {
                arg: self.expr_field("arg")?,
                resulttype: self.oid("resulttype")?,
                resultcollid: self.oid("resultcollid")?,
                coerceformat: self.coercion_form("coerceformat")?,
                location: self.location()?,
            }),
            "CONVERTROWTYPEEXPR" => Expr::ConvertRowtype(Box::new(ConvertRowtypeExpr {
                arg: *self.expr_field("arg")?,
                resulttype: self.oid("resulttype")?,
                convertformat: self.coercion_form("convertformat")?,
                location: self.location()?,
            })),
            "ARRAYCOERCEEXPR" => Expr::ArrayCoerce(ArrayCoerceExpr {
                arg: self.expr_field("arg")?,
                elemexpr: self.expr_field("elemexpr")?,
                resulttype: self.oid("resulttype")?,
                resulttypmod: self.int("resulttypmod")?,
                resultcollid: self.oid("resultcollid")?,
                coerceformat: self.coercion_form("coerceformat")?,
                location: self.location()?,
            }),
            "CASEEXPR" => Expr::Case(CaseExpr {
                casetype: self.oid("casetype")?,
                casecollid: self.oid("casecollid")?,
                arg: self.node_field("arg")?.map(Box::new),
                args: self.list_field("args", Reader::case_when)?,
                defresult: self.expr_field("defresult")?,
                location: self.location()?,
            }),
            "CASETESTEXPR" => Expr::CaseTest(CaseTestExpr {
                type_id: self.oid("typeId")?,
                type_mod: self.int("typeMod")?,
                collation: self.oid("collation")?,
            }),
            "JSONVALUEEXPR" => Expr::JsonValueExpr(Box::new(JsonValueExpr {
                raw_expr: *self.expr_field("raw_expr")?,
                formatted_expr: self.node_field("formatted_expr")?,
                format: self.json_format("format")?,
            })),
            "JSONCONSTRUCTOREXPR" => {
                use JsonCtorType as T;
                let ctype = match self.int("type")? {
                    1 => T::Object,
                    2 => T::Array,
                    3 => T::ArrayQuery,
                    4 => T::ObjectAgg,
                    5 => T::ArrayAgg,
                    6 => T::Parse,
                    7 => T::Scalar,
                    8 => T::Serialize,
                    _ => return Err(self.bad()),
                };
                let args = self.list_field("args", Reader::expr)?;
                let func = self.node_field("func")?;
                let coercion = self.node_field("coercion")?;
                self.expect(":returning")?;
                self.expect("{")?;
                self.expect("JSONRETURNING")?;
                let format = self.json_format("format")?;
                let typid = self.oid("typid")?;
                let typmod = self.int("typmod")?;
                self.expect("}")?;
                self.expect(":orig_query")?;
                let orig_query = if self.peek() == Some("<>") {
                    self.token();
                    None
                } else {
                    Some(Box::new(self.query()?))
                };
                self.expect(":format")?;
                let ifmt = if self.peek() == Some("<>") {
                    self.token();
                    None
                } else {
                    Some(self.json_format_body()?)
                };
                Expr::JsonConstructor(Box::new(JsonConstructorExpr {
                    ctype,
                    args,
                    func,
                    coercion,
                    returning: JsonReturning {
                        format,
                        typid,
                        typmod,
                    },
                    absent_on_null: self.boolean("absent_on_null")?,
                    unique: self.boolean("unique")?,
                    orig_query,
                    format: ifmt,
                    location: self.location()?,
                }))
            }
            "JSONEXPR" => {
                use parser::ast::{JsonBehaviorType as B, JsonExprOp as Op, JsonWrapper as W};
                let op = match self.int("op")? {
                    0 => Op::Exists,
                    1 => Op::Query,
                    2 => Op::Value,
                    _ => Op::Table,
                };
                let column_name = match self.field("column_name")? {
                    "<>" => None,
                    c => Some(c.replace('\\', "")),
                };
                let formatted_expr = *self.expr_field("formatted_expr")?;
                let format = self.json_format("format")?;
                let path_spec = *self.expr_field("path_spec")?;
                let _ = self.token();
                let mut passing_names = Vec::new();
                match self.token() {
                    Some("<>") => {}
                    Some("(") => {
                        while self.peek() != Some(")") {
                            let t = self.token().ok_or_else(|| self.bad())?;
                            passing_names.push(t.trim_matches('"').replace('\\', ""));
                        }
                        self.expect(")")?;
                    }
                    _ => return Err(self.bad()),
                }
                let passing_values = self.list_field("passing_values", Reader::expr)?;
                self.expect(":returning")?;
                self.expect("{")?;
                self.expect("JSONRETURNING")?;
                let rformat = self.json_format("format")?;
                let typid = self.oid("typid")?;
                let typmod = self.int("typmod")?;
                self.expect("}")?;
                let beh = |this: &mut Reader<'a>, name: &str| -> Result<Option<JsonBehavior>> {
                    match this.token() {
                        Some(t) if t.strip_prefix(':') == Some(name) => {}
                        _ => return Err(this.bad()),
                    }
                    match this.token() {
                        Some("<>") => return Ok(None),
                        Some("{") => {}
                        _ => return Err(this.bad()),
                    }
                    this.expect("JSONBEHAVIOR")?;
                    let btype = match this.int("btype")? {
                        0 => B::Null,
                        1 => B::Error,
                        2 => B::Empty,
                        3 => B::True,
                        4 => B::False,
                        5 => B::Unknown,
                        6 => B::EmptyArray,
                        7 => B::EmptyObject,
                        _ => B::Default,
                    };
                    let expr = this.node_field("expr")?;
                    let coerce = this.boolean("coerce")?;
                    let location = this.location()?;
                    this.expect("}")?;
                    Ok(Some(JsonBehavior {
                        btype,
                        expr,
                        coerce,
                        location,
                    }))
                };
                let on_empty = beh(self, "on_empty")?;
                let on_error = beh(self, "on_error")?;
                Expr::JsonExpr(Box::new(JsonExpr {
                    op,
                    column_name,
                    formatted_expr,
                    format,
                    path_spec,
                    passing_names,
                    passing_values,
                    returning: JsonReturning {
                        format: rformat,
                        typid,
                        typmod,
                    },
                    on_empty,
                    on_error,
                    use_io_coercion: self.boolean("use_io_coercion")?,
                    use_json_coercion: self.boolean("use_json_coercion")?,
                    wrapper: match self.int("wrapper")? {
                        1 => W::None,
                        2 => W::Conditional,
                        3 => W::Unconditional,
                        _ => W::Unspec,
                    },
                    omit_quotes: self.boolean("omit_quotes")?,
                    collation: self.oid("collation")?,
                    location: self.location()?,
                }))
            }
            "JSONISPREDICATE" => {
                use parser::ast::JsonValueType as V;
                let expr = *self.expr_field("expr")?;
                self.fixed("format", "<>")?;
                Expr::JsonIsPredicate(Box::new(JsonIsPredicate {
                    expr,
                    item_type: match self.int("item_type")? {
                        0 => V::Any,
                        1 => V::Object,
                        2 => V::Array,
                        _ => V::Scalar,
                    },
                    unique_keys: self.boolean("unique_keys")?,
                    expr_base_type: self.oid("exprBaseType")?,
                    location: self.location()?,
                }))
            }
            "COALESCEEXPR" => Expr::Coalesce(CoalesceExpr {
                coalescetype: self.oid("coalescetype")?,
                coalescecollid: self.oid("coalescecollid")?,
                args: self.list_field("args", Reader::expr)?,
                location: self.location()?,
                syn: self.coalesce_syn()?,
            }),
            "XMLEXPR" => {
                use parser::ast::XmlExprOp as O;
                let op = match self.int("op")? {
                    0 => O::Concat,
                    1 => O::Element,
                    2 => O::Forest,
                    3 => O::Parse,
                    4 => O::Pi,
                    5 => O::Root,
                    6 => O::Serialize,
                    7 => O::Document,
                    _ => return Err(self.bad()),
                };
                let name = self.opt_string("name")?;
                let mut args = self.list_field("named_args", Reader::expr)?;
                self.expect(":arg_names")?;
                let arg_names = self.strings()?;
                args.extend(self.list_field("args", Reader::expr)?);
                let xmloption = match self.int("xmloption")? {
                    0 => parser::ast::XmlOptionType::Document,
                    _ => parser::ast::XmlOptionType::Content,
                };
                Expr::XmlExpr(Box::new(crate::nodes::XmlExpr {
                    op,
                    name,
                    arg_names,
                    args,
                    xmloption,
                    indent: self.boolean("indent")?,
                    typ: self.oid("type")?,
                    typmod: self.int("typmod")?,
                    location: self.location()?,
                }))
            }
            "MINMAXEXPR" => Expr::MinMax(MinMaxExpr {
                minmaxtype: self.oid("minmaxtype")?,
                minmaxcollid: self.oid("minmaxcollid")?,
                inputcollid: self.oid("inputcollid")?,
                op: match self.int("op")? {
                    0 => parser::ast::MinMaxOp::IsGreatest,
                    _ => parser::ast::MinMaxOp::IsLeast,
                },
                args: self.list_field("args", Reader::expr)?,
                location: self.location()?,
            }),
            "ARRAYEXPR" => {
                let a = ArrayExpr {
                    array_typeid: self.oid("array_typeid")?,
                    array_collid: self.oid("array_collid")?,
                    element_typeid: self.oid("element_typeid")?,
                    elements: self.list_field("elements", Reader::expr)?,
                    multidims: self.boolean("multidims")?,
                    location: Loc(-1),
                    list_start: Loc(-1),
                    list_end: Loc(-1),
                };
                self.int("list_start")?;
                self.int("list_end")?;
                Expr::Array(ArrayExpr {
                    location: self.location()?,
                    list_start: Loc(-1),
                    list_end: Loc(-1),
                    ..a
                })
            }
            "ROWEXPR" => {
                let args = self.list_field("args", Reader::expr)?;
                let row_typeid = self.oid("row_typeid")?;
                let row_format = self.coercion_form("row_format")?;
                self.expect(":colnames")?;
                let colnames = self.strings()?;
                Expr::Row(RowExpr {
                    args,
                    row_typeid,
                    row_format,
                    colnames,
                    wholerow: Syn::default(),
                    location: self.location()?,
                })
            }
            "FIELDSELECT" => Expr::FieldSelect(Box::new(FieldSelect {
                arg: *self.expr_field("arg")?,
                fieldnum: self.num("fieldnum")?,
                resulttype: self.oid("resulttype")?,
                resulttypmod: self.int("resulttypmod")?,
                resultcollid: self.oid("resultcollid")?,
            })),
            "FIELDSTORE" => Expr::FieldStore(Box::new(FieldStore {
                arg: *self.expr_field("arg")?,
                newvals: self.list_field("newvals", Reader::expr)?,
                fieldnums: self.num_list("fieldnums")?,
                resulttype: self.oid("resulttype")?,
            })),
            "ROWCOMPARE" => Expr::RowCompare(Box::new(RowCompareExpr {
                rctype: self.int("cmptype")? as i16,
                opnos: self.num_list("opnos")?,
                opfamilies: self.num_list("opfamilies")?,
                inputcollids: self.num_list("inputcollids")?,
                largs: self.list_field("largs", Reader::expr)?,
                rargs: self.list_field("rargs", Reader::expr)?,
            })),
            "SUBSCRIPTINGREF" => Expr::SubscriptingRef(Box::new(SubscriptingRef {
                refcontainertype: self.oid("refcontainertype")?,
                refelemtype: self.oid("refelemtype")?,
                refrestype: self.oid("refrestype")?,
                reftypmod: self.int("reftypmod")?,
                refcollid: self.oid("refcollid")?,
                refupperindexpr: self.list_field("refupperindexpr", Reader::node)?,
                reflowerindexpr: self.list_field("reflowerindexpr", Reader::node)?,
                refexpr: *self.expr_field("refexpr")?,
                refassgnexpr: self.node_field("refassgnexpr")?,
            })),
            "NULLTEST" => Expr::NullTest(NullTest {
                arg: self.expr_field("arg")?,
                nulltesttype: match self.int("nulltesttype")? {
                    0 => NullTestType::IsNull,
                    1 => NullTestType::IsNotNull,
                    _ => return Err(self.bad()),
                },
                argisrow: self.boolean("argisrow")?,
                location: self.location()?,
            }),
            "BOOLEANTEST" => Expr::BooleanTest(BooleanTest {
                arg: self.expr_field("arg")?,
                booltesttype: {
                    use BoolTestType::*;
                    let v = self.int("booltesttype")?;
                    *[
                        IsTrue,
                        IsNotTrue,
                        IsFalse,
                        IsNotFalse,
                        IsUnknown,
                        IsNotUnknown,
                    ]
                    .get(usize::try_from(v).map_err(|_| self.bad())?)
                    .ok_or_else(|| self.bad())?
                },
                location: self.location()?,
            }),
            "COERCETODOMAIN" => Expr::CoerceToDomain(CoerceToDomain {
                arg: self.expr_field("arg")?,
                resulttype: self.oid("resulttype")?,
                resulttypmod: self.int("resulttypmod")?,
                resultcollid: self.oid("resultcollid")?,
                coercionformat: self.coercion_form("coercionformat")?,
                location: self.location()?,
            }),
            "COERCETODOMAINVALUE" => Expr::CoerceToDomainValue(CoerceToDomainValue {
                type_id: self.oid("typeId")?,
                type_mod: self.int("typeMod")?,
                collation: self.oid("collation")?,
                location: self.location()?,
            }),
            "SQLVALUEFUNCTION" => Expr::SqlValueFunction(SqlValueFunction {
                op: {
                    let v = self.int("op")?;
                    sql_value_function_op(v).ok_or_else(|| self.bad())?
                },
                typ: self.oid("type")?,
                typmod: self.int("typmod")?,
                location: self.location()?,
            }),
            "PARAM" => {
                let paramkind = match self.int("paramkind")? {
                    0 => ParamKind::Extern,
                    1 => ParamKind::Exec,
                    2 => ParamKind::Sublink,
                    3 => ParamKind::MultiExpr,
                    _ => return Err(self.bad()),
                };
                Expr::Param(Param {
                    paramkind,
                    paramid: self.num("paramid")?,
                    paramtype: self.oid("paramtype")?,
                    paramtypmod: self.int("paramtypmod")?,
                    paramcollid: self.oid("paramcollid")?,
                    location: self.location()?,
                })
            }
            "MERGESUPPORTFUNC" => Expr::MergeSupportFunc(MergeSupportFunc {
                msftype: self.oid("msftype")?,
                msfcollid: self.oid("msfcollid")?,
                location: Loc(self.int("location")?),
            }),
            "NEXTVALUEEXPR" => Expr::NextValue(NextValueExpr {
                seqid: self.oid("seqid")?,
                type_id: self.oid("typeId")?,
            }),
            "SUBLINK" => {
                let sub_link_type = match self.int("subLinkType")? {
                    0 => SubLinkType::Exists,
                    1 => SubLinkType::All,
                    2 => SubLinkType::Any,
                    3 => SubLinkType::RowCompare,
                    4 => SubLinkType::Expr,
                    5 => SubLinkType::MultiExpr,
                    6 => SubLinkType::Array,
                    _ => return Err(unsupported("subLinkType", "0 to 4 or 6")),
                };
                let sub_link_id = self.num("subLinkId")?;
                let testexpr = self.node_field("testexpr")?;
                self.skip_field("operName")?;
                self.expect(":subselect")?;
                let subselect = self.query()?;
                // exprType & co.; `rewrite::complete` makes ARRAY's the
                // array type.
                let (mut typ, mut typmod, mut collid) = (types::typoid::BOOL, -1, 0);
                if matches!(sub_link_type, SubLinkType::Expr | SubLinkType::Array)
                    && let Some(t) = subselect.target_list.iter().find(|t| !t.resjunk)
                {
                    typ = t.expr.typ();
                    typmod = t.expr.typmod();
                    collid = t.expr.collation();
                }
                if sub_link_type == SubLinkType::MultiExpr {
                    typ = catalog::pseudo::RECORD;
                }
                Expr::SubLink(Box::new(SubLink {
                    sub_link_type,
                    testexpr,
                    subselect: Box::new(subselect),
                    sub_link_id,
                    out_col: 0,
                    volatile_test: false,
                    typ,
                    typmod,
                    collid,
                    location: self.location()?,
                }))
            }
            "AGGREF" => {
                let aggfnoid = self.oid("aggfnoid")?;
                let aggtype = self.oid("aggtype")?;
                let aggcollid = self.oid("aggcollid")?;
                let inputcollid = self.oid("inputcollid")?;
                self.oid("aggtranstype")?;
                let aggargtypes = self.num_list("aggargtypes")?;
                let aggdirectargs = self.list_field("aggdirectargs", Reader::expr)?;
                let args = self.list_field("args", Reader::target_entry)?;
                let aggorder = self.list_field("aggorder", Reader::sort_clause)?;
                let aggdistinct = self.list_field("aggdistinct", Reader::sort_clause)?;
                let aggfilter = self.node_field("aggfilter")?;
                let aggstar = self.boolean("aggstar")?;
                let aggvariadic = self.boolean("aggvariadic")?;
                let aggkind = self.char_field("aggkind")?;
                let aggpresorted = self.boolean("aggpresorted")?;
                let agglevelsup = self.num("agglevelsup")?;
                self.fixed("aggsplit", "0")?;
                self.int("aggno")?;
                self.int("aggtransno")?;
                Expr::Aggref(Box::new(Aggref {
                    aggfnoid,
                    aggdirectargs,
                    aggtype,
                    aggcollid,
                    inputcollid,
                    aggargtypes,
                    args,
                    aggorder,
                    aggdistinct,
                    aggfilter,
                    aggstar,
                    aggvariadic,
                    aggkind,
                    aggpresorted,
                    agglevelsup,
                    location: self.location()?,
                }))
            }
            "GROUPINGFUNC" => {
                let args = self.list_field("args", Reader::expr)?;
                let refs = self.num_list("refs")?;
                self.fixed("cols", "<>")?;
                Expr::GroupingFunc(Box::new(GroupingFunc {
                    args,
                    refs,
                    agglevelsup: self.num("agglevelsup")?,
                    location: self.location()?,
                }))
            }
            "WINDOWFUNC" => {
                let winfnoid = self.oid("winfnoid")?;
                let wintype = self.oid("wintype")?;
                let wincollid = self.oid("wincollid")?;
                let inputcollid = self.oid("inputcollid")?;
                let args = self.list_field("args", Reader::expr)?;
                let aggfilter = self.node_field("aggfilter")?;
                self.fixed("runCondition", "<>")?;
                Expr::WindowFunc(Box::new(WindowFunc {
                    winfnoid,
                    wintype,
                    wincollid,
                    inputcollid,
                    args,
                    aggfilter,
                    winref: self.num("winref")?,
                    winstar: self.boolean("winstar")?,
                    winagg: self.boolean("winagg")?,
                    ignore_nulls: self.int("ignore_nulls")?,
                    location: self.location()?,
                }))
            }
            _ => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "node type %s is not supported yet", name
                ));
            }
        })
    }

    /// `readDatum`: `len [ b b ... ]`. By-value: always 8 bytes (a
    /// `Datum`), of which the low `constlen` are the value.
    fn datum(&mut self, constlen: i16, byval: bool) -> Result<Datum> {
        let len: usize = self
            .token()
            .and_then(|t| t.parse().ok())
            .ok_or_else(|| self.bad())?;
        self.expect("[")?;
        let n = if byval { 8 } else { len };
        let mut bytes = Vec::with_capacity(n);
        for _ in 0..n {
            // Signed or unsigned, depending on the writer's `char`.
            let v: i32 = self
                .token()
                .and_then(|t| t.parse().ok())
                .ok_or_else(|| self.bad())?;
            bytes.push(v as u8);
        }
        self.expect("]")?;
        if byval {
            if !matches!(constlen, 1 | 2 | 4 | 8) || len != constlen as usize {
                return Err(self.bad());
            }
            let mut w = [0u8; 8];
            w[..len].copy_from_slice(&bytes[..len]);
            return Ok(Datum::ByVal(u64::from_le_bytes(w)));
        }
        match constlen {
            -1 => {
                // A plain 4-byte varlena header (the only kind in a Const).
                let hdr = bytes
                    .get(..4)
                    .map(|h| u32::from_le_bytes(h.try_into().unwrap()))
                    .ok_or_else(|| self.bad())?;
                if hdr & 3 != 0 || (hdr >> 2) as usize != len {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "compressed or short varlena constants are not supported yet"
                    ));
                }
                Ok(Datum::from_bytes(&bytes[4..]))
            }
            -2 => match bytes.split_last() {
                Some((0, s)) => Ok(Datum::from_bytes(s)),
                _ => Err(self.bad()),
            },
            n if n > 0 && n as usize == len => Ok(Datum::from_bytes(bytes)),
            _ => Err(self.bad()),
        }
    }
}

/// `stringToNode` of a SQL function's `prosqlbody`: a Query (`RETURN`),
/// or a List holding a List of Queries (BEGIN ATOMIC).
pub fn string_to_body(s: &str) -> Result<Vec<Query>> {
    let mut r = Reader {
        s,
        pos: 0,
        nothing: false,
        joins: Vec::new(),
    };
    let out = if r.peek() == Some("(") {
        r.expect("(")?;
        let l = r.list(Reader::query)?;
        r.expect(")")?;
        l
    } else {
        vec![r.query()?]
    };
    r.end()?;
    Ok(out)
}

/// `stringToNode` of a rule's `pg_rewrite.ev_action`: `None` for a
/// NOTHING action.
pub fn string_to_rule_actions(s: &str) -> Result<Vec<Option<Query>>> {
    let mut r = Reader {
        s,
        pos: 0,
        nothing: false,
        joins: Vec::new(),
    };
    let l = r.list(|r| {
        r.nothing = false;
        let q = r.query()?;
        Ok((!r.nothing).then_some(q))
    })?;
    r.end()?;
    Ok(l)
}

/// `stringToNode` of `pg_rewrite.ev_action`: a List of Queries.
pub fn string_to_queries(s: &str) -> Result<Vec<Query>> {
    let mut r = Reader {
        s,
        pos: 0,
        nothing: false,
        joins: Vec::new(),
    };
    let l = r.list(Reader::query)?;
    r.end()?;
    Ok(l)
}

fn unsupported(field: &str, want: &str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "node field %s other than %s is not supported yet", field, want
    )
}

/// A NULL `int4`, for list entries we have no node for.
fn null_int4() -> Expr {
    Expr::Const(Const {
        consttype: types::typoid::INT4,
        consttypmod: -1,
        constcollid: 0,
        constlen: 4,
        value: None,
        location: Loc(-1),
    })
}

impl Reader<'_> {
    /// Skip a value: a token, or a balanced `(...)` / `{...}`.
    fn skip_value(&mut self) -> Result<()> {
        let mut depth = 0;
        loop {
            match self.token().ok_or_else(|| self.bad())? {
                "(" | "{" => depth += 1,
                ")" | "}" => depth -= 1,
                _ => {}
            }
            if depth <= 0 {
                return Ok(());
            }
        }
    }

    /// The optional `:joinsyn rti attno levelsup` after a COALESCE's location.
    fn coalesce_syn(&mut self) -> Result<Syn> {
        if self.peek() != Some(":joinsyn") {
            return Ok(Syn::default());
        }
        self.token();
        let (a, b, c) = (self.token(), self.token(), self.token());
        let p = |t: Option<&str>| t.and_then(|t| t.parse::<i64>().ok());
        match (p(a), p(b), p(c)) {
            (Some(a), Some(b), Some(c)) => Ok(Syn(a as usize, b as i16, c as u32)),
            _ => Err(self.bad()),
        }
    }

    fn skip_field(&mut self, name: &str) -> Result<()> {
        match self.token() {
            Some(t) if t.strip_prefix(':') == Some(name) => self.skip_value(),
            _ => Err(self.bad()),
        }
    }

    fn opt_string(&mut self, name: &str) -> Result<Option<String>> {
        if self.peek_field_value(name)? == Some("<>") {
            self.field(name)?;
            return Ok(None);
        }
        self.string(name).map(Some)
    }

    /// The value token of field `name`, without consuming anything.
    fn peek_field_value(&mut self, name: &str) -> Result<Option<&str>> {
        let save = self.pos;
        let t = self.field(name);
        self.pos = save;
        t.map(Some)
    }

    /// A `char` field: `<>` is `'\0'`.
    fn char_field(&mut self, name: &str) -> Result<u8> {
        let t = self.field(name)?;
        Ok(if t == "<>" {
            0
        } else {
            *t.as_bytes().last().unwrap_or(&0)
        })
    }

    /// An integer or OID list: `<>` or `(i 1 2)` / `(o 25 16)`.
    fn num_list<T: std::str::FromStr>(&mut self, name: &str) -> Result<Vec<T>> {
        match self.token() {
            Some(t) if t.strip_prefix(':') == Some(name) => {}
            _ => return Err(self.bad()),
        }
        match self.token() {
            Some("<>") => return Ok(Vec::new()),
            Some("(") => {}
            _ => return Err(self.bad()),
        }
        if !matches!(self.token(), Some("i" | "o")) {
            return Err(self.bad());
        }
        let mut out = Vec::new();
        loop {
            match self.token().ok_or_else(|| self.bad())? {
                ")" => return Ok(out),
                t => out.push(t.parse().map_err(|_| self.bad())?),
            }
        }
    }

    /// A list of String nodes: `<>` or `("a" "b")`.
    fn strings(&mut self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        match self.token() {
            Some("<>") => {}
            Some("(") => loop {
                match self.token().ok_or_else(|| self.bad())? {
                    ")" => break,
                    t => {
                        let t = t
                            .strip_prefix('"')
                            .and_then(|t| t.strip_suffix('"'))
                            .ok_or_else(|| self.bad())?;
                        let mut s = String::new();
                        let mut esc = false;
                        for c in t.chars() {
                            if c == '\\' && !esc {
                                esc = true;
                            } else {
                                s.push(c);
                                esc = false;
                            }
                        }
                        out.push(s);
                    }
                }
            },
            _ => return Err(self.bad()),
        }
        Ok(out)
    }

    fn alias(&mut self) -> Result<Option<Alias>> {
        match self.token() {
            Some("<>") => return Ok(None),
            Some("{") => {}
            _ => return Err(self.bad()),
        }
        self.expect("ALIAS")?;
        let aliasname = self.string("aliasname")?;
        self.expect(":colnames")?;
        let colnames = self.strings()?;
        self.expect("}")?;
        Ok(Some(Alias {
            aliasname,
            colnames: colnames.into(),
        }))
    }

    /// `_readRangeTblEntry`.
    fn rte(&mut self) -> Result<(RangeTblEntry, bool)> {
        self.expect("{")?;
        self.expect("RANGETBLENTRY")?;
        self.expect(":alias")?;
        let alias = self.alias()?;
        self.expect(":eref")?;
        let eref = self.alias()?.ok_or_else(|| self.bad())?;
        let mut security_barrier = false;
        let mut tablesample = None;
        let kind = match self.int("rtekind")? {
            0 => {
                let relid = self.oid("relid")?;
                let inh = self.boolean("inh")?;
                let relkind = self.char_field("relkind")?;
                self.int("rellockmode")?;
                self.int("perminfoindex")?;
                self.expect(":tablesample")?;
                if self.peek() == Some("<>") {
                    self.token();
                } else {
                    self.expect("{")?;
                    self.expect("TABLESAMPLECLAUSE")?;
                    let tsmhandler = self.oid("tsmhandler")?;
                    let args = self.list_field("args", Reader::expr)?;
                    let repeatable = self.node_field("repeatable")?;
                    self.expect("}")?;
                    tablesample = Some(Box::new(TableSampleClause {
                        tsmhandler,
                        args,
                        repeatable,
                        fract: None,
                    }));
                }
                RteKind::Relation {
                    relid,
                    relkind,
                    inh,
                }
            }
            1 => {
                self.expect(":subquery")?;
                let q = self.query()?;
                security_barrier = self.boolean("security_barrier")?;
                for f in ["relid", "inh", "relkind", "rellockmode", "perminfoindex"] {
                    self.skip_field(f)?;
                }
                RteKind::Subquery(Box::new(q))
            }
            2 => {
                let jointype = self.join_type()?;
                let merged = self.num("joinmergedcols")?;
                let aliasvars = self.list_field("joinaliasvars", Reader::node)?;
                let left = self.num_list("joinleftcols")?;
                let right = self.num_list("joinrightcols")?;
                self.skip_field("join_using_alias")?;
                self.joins.push((merged, left, right));
                RteKind::Join {
                    jointype,
                    // Dropped columns are NULL entries.
                    aliasvars: aliasvars
                        .into_iter()
                        .map(|e| e.unwrap_or_else(null_int4))
                        .collect(),
                }
            }
            3 => {
                let functions = self.list_field("functions", Reader::range_function)?;
                RteKind::Function {
                    functions,
                    ordinality: self.boolean("funcordinality")?,
                }
            }
            4 => {
                self.expect(":tablefunc")?;
                RteKind::TableFunc(Box::new(self.table_func()?))
            }
            5 => {
                self.expect(":values_lists")?;
                let lists = self.list(|r| r.list(Reader::expr))?;
                let coltypes = self.num_list("coltypes")?;
                let coltypmods = self.num_list("coltypmods")?;
                self.skip_field("colcollations")?;
                RteKind::Values {
                    lists,
                    coltypes,
                    coltypmods,
                }
            }
            6 => {
                let ctename = self.string("ctename")?;
                let levelsup = self.num("ctelevelsup")?;
                let self_reference = self.boolean("self_reference")?;
                for f in ["coltypes", "coltypmods", "colcollations"] {
                    self.skip_field(f)?;
                }
                RteKind::Cte {
                    ctename,
                    levelsup,
                    self_reference,
                }
            }
            9 => RteKind::Group {
                exprs: self.list_field("groupexprs", Reader::expr)?,
            },
            _ => return Err(unsupported("rtekind", "0 to 6 or 9")),
        };
        let lateral = self.boolean("lateral")?;
        self.boolean("inFromCl")?;
        self.fixed("securityQuals", "<>")?;
        self.expect("}")?;
        Ok((
            RangeTblEntry {
                kind,
                alias,
                eref,
                security_barrier,
                security_quals: Vec::new(),
                perm: None,
                tablesample,
            },
            lateral,
        ))
    }

    /// `_readTableFunc`.
    fn table_func(&mut self) -> Result<TableFunc> {
        self.expect("{")?;
        self.expect("TABLEFUNC")?;
        let functype = self.int("functype")?;
        let ns_uris = self.list_field("ns_uris", Reader::expr)?;
        self.expect(":ns_names")?;
        let ns_names = self.opt_strings()?;
        let docexpr = *self.expr_field("docexpr")?;
        let rowexpr = self.node_field("rowexpr")?;
        self.expect(":colnames")?;
        let colnames = self.strings()?;
        let coltypes = self.num_list("coltypes")?;
        let coltypmods = self.num_list("coltypmods")?;
        let colcollations = self.num_list("colcollations")?;
        let colexprs = self.list_field("colexprs", Reader::node)?;
        let coldefexprs = self.list_field("coldefexprs", Reader::node)?;
        let colvalexprs = self.list_field("colvalexprs", Reader::node)?;
        self.skip_field("passingvalexprs")?;
        self.expect(":notnulls")?;
        let notnull_cols = self.bitmapset()?;
        self.expect(":plan")?;
        let plan = if functype == 0 {
            self.expect("<>")?;
            let notnulls = (0..colnames.len() as i32)
                .map(|i| notnull_cols.contains(&i))
                .collect();
            TableFuncPlan::Xml(Box::new(XmlTable {
                ns_uris,
                ns_names,
                rowexpr: rowexpr.ok_or_else(|| self.bad())?,
                colexprs,
                coldefexprs,
                notnulls,
                ordinalitycol: 0,
            }))
        } else {
            TableFuncPlan::Json(self.json_table_plan()?)
        };
        let ordinalitycol = self.int("ordinalitycol")?;
        let location = self.location()?;
        self.expect("}")?;
        let mut plan = plan;
        if let TableFuncPlan::Xml(x) = &mut plan {
            x.ordinalitycol = ordinalitycol;
        }
        Ok(TableFunc {
            docexpr,
            colnames,
            coltypes,
            coltypmods,
            colcollations,
            colvalexprs,
            plan,
            lateral: false,
            location,
        })
    }

    /// A Bitmapset: `(b 1 2)`.
    fn bitmapset(&mut self) -> Result<Vec<i32>> {
        if self.token() != Some("(") || self.token() != Some("b") {
            return Err(self.bad());
        }
        let mut out = Vec::new();
        loop {
            match self.token().ok_or_else(|| self.bad())? {
                ")" => return Ok(out),
                t => out.push(t.parse().map_err(|_| self.bad())?),
            }
        }
    }

    /// A list of String nodes, `<>` for a NULL entry.
    fn opt_strings(&mut self) -> Result<Vec<Option<String>>> {
        let mut out = Vec::new();
        match self.token() {
            Some("<>") => return Ok(out),
            Some("(") => {}
            _ => return Err(self.bad()),
        }
        loop {
            match self.token().ok_or_else(|| self.bad())? {
                ")" => return Ok(out),
                "<>" => out.push(None),
                t => {
                    let t = t
                        .strip_prefix('"')
                        .and_then(|t| t.strip_suffix('"'))
                        .ok_or_else(|| self.bad())?;
                    let mut s = String::new();
                    let mut esc = false;
                    for c in t.chars() {
                        if c == '\\' && !esc {
                            esc = true;
                        } else {
                            s.push(c);
                            esc = false;
                        }
                    }
                    out.push(Some(s));
                }
            }
        }
    }

    fn json_table_plan(&mut self) -> Result<JsonTablePlan> {
        self.expect("{")?;
        let p = match self.token() {
            Some("JSONTABLEPATHSCAN") => {
                self.expect(":path")?;
                self.expect("{")?;
                self.expect("JSONTABLEPATH")?;
                let path = match *self.expr_field("value")? {
                    Expr::Const(c) => c,
                    _ => return Err(self.bad()),
                };
                let name = self.string("name")?;
                self.expect("}")?;
                let error_on_error = self.boolean("errorOnError")?;
                self.expect(":child")?;
                let child = match self.peek() {
                    Some("<>") => {
                        self.token();
                        None
                    }
                    _ => Some(Box::new(self.json_table_plan()?)),
                };
                JsonTablePlan::PathScan(JsonTablePathScan {
                    path,
                    name,
                    error_on_error,
                    child,
                    col_min: self.int("colMin")?,
                    col_max: self.int("colMax")?,
                })
            }
            Some("JSONTABLESIBLINGJOIN") => {
                self.expect(":lplan")?;
                let l = self.json_table_plan()?;
                self.expect(":rplan")?;
                let r = self.json_table_plan()?;
                JsonTablePlan::SiblingJoin(Box::new(l), Box::new(r))
            }
            _ => return Err(self.bad()),
        };
        self.expect("}")?;
        Ok(p)
    }

    fn join_type(&mut self) -> Result<parser::ast::JoinType> {
        use parser::ast::JoinType::*;
        Ok(match self.int("jointype")? {
            0 => Inner,
            1 => Left,
            2 => Full,
            3 => Right,
            _ => return Err(unsupported("jointype", "0 to 3")),
        })
    }

    fn range_function(&mut self) -> Result<RangeTblFunction> {
        self.expect("{")?;
        self.expect("RANGETBLFUNCTION")?;
        let funcexpr = *self.expr_field("funcexpr")?;
        let colcount = self.num("funccolcount")?;
        self.expect(":funccolnames")?;
        let names = self.strings()?;
        let types: Vec<Oid> = self.num_list("funccoltypes")?;
        let mods: Vec<i32> = self.num_list("funccoltypmods")?;
        for f in ["funccolcollations", "funcparams"] {
            self.skip_field(f)?;
        }
        self.expect("}")?;
        Ok(RangeTblFunction {
            funcexpr,
            colcount,
            coldefs: (names.into_iter().zip(types).zip(mods))
                .map(|((n, t), m)| (n, t, m))
                .collect(),
        })
    }

    /// A join tree node: `RANGETBLREF` or `JOINEXPR`.
    fn join_node(&mut self) -> Result<JoinNode> {
        self.expect("{")?;
        let n = match self.token() {
            Some("RANGETBLREF") => JoinNode::Rel(self.num("rtindex")?),
            Some("JOINEXPR") => {
                let jointype = self.join_type()?;
                let natural = self.boolean("isNatural")?;
                self.expect(":larg")?;
                let larg = self.join_node()?;
                self.expect(":rarg")?;
                let rarg = self.join_node()?;
                self.expect(":usingClause")?;
                let using = self.strings()?;
                self.expect(":join_using_alias")?;
                let using_alias = self.alias()?;
                let quals = self.node_field("quals")?;
                self.skip_field("alias")?;
                JoinNode::Join(Box::new(JoinTree {
                    jointype,
                    larg,
                    rarg,
                    quals,
                    rtindex: self.num("rtindex")?,
                    info: JoinInfo {
                        using,
                        natural,
                        using_alias,
                        ..Default::default()
                    },
                }))
            }
            _ => return Err(self.bad()),
        };
        self.expect("}")?;
        Ok(n)
    }

    /// `:onConflict`: `<>` or an `ONCONFLICTEXPR` (see out.rs `on_conflict`).
    fn on_conflict(&mut self) -> Result<Option<Box<OnConflictExpr>>> {
        if self.peek_field_value("onConflict")? == Some("<>") {
            self.field("onConflict")?;
            return Ok(None);
        }
        self.expect(":onConflict")?;
        self.expect("{")?;
        self.expect("ONCONFLICTEXPR")?;
        let action = match self.int("action")? {
            1 => OnConflictKind::Nothing,
            2 => OnConflictKind::Update,
            3 => OnConflictKind::Select,
            _ => return Err(self.bad()),
        };
        let arbiter_elems = self.list_field("arbiterElems", |r| {
            r.expect("{")?;
            r.expect("INFERENCEELEM")?;
            let e = InferenceElem {
                expr: *r.expr_field("expr")?,
                infercollid: r.oid("infercollid")?,
                inferopclass: r.oid("inferopclass")?,
            };
            r.expect("}")?;
            Ok(e)
        })?;
        let arbiter_where = self.node_field("arbiterWhere")?;
        let constraint = self.oid("constraint")?;
        let lock_strength = self.num("lockStrength")?;
        let set = (self
            .list_field("onConflictSet", Reader::target_entry)?
            .into_iter())
        .map(|t| (t.resno, t.expr))
        .collect();
        let where_clause = self.node_field("onConflictWhere")?;
        let excl_rel_index = self.num("exclRelIndex")?;
        self.skip_field("exclRelTlist")?;
        self.expect("}")?;
        Ok(Some(Box::new(OnConflictExpr {
            action,
            arbiter_elems,
            arbiter_where,
            constraint,
            set,
            where_clause,
            excl_rel_index,
            lock_strength,
        })))
    }

    fn merge_action(&mut self) -> Result<MergeAction> {
        use parser::ast::{MergeMatchKind as M, OverridingKind as O};
        self.expect("{")?;
        self.expect("MERGEACTION")?;
        let match_kind = match self.int("matchKind")? {
            0 => M::Matched,
            1 => M::NotMatchedBySource,
            2 => M::NotMatchedByTarget,
            _ => return Err(self.bad()),
        };
        let command = match self.int("commandType")? {
            2 => parser::ast::CmdType::Update,
            3 => parser::ast::CmdType::Insert,
            4 => parser::ast::CmdType::Delete,
            7 => parser::ast::CmdType::Nothing,
            _ => return Err(self.bad()),
        };
        let override_ = match self.int("override")? {
            0 => O::NotSet,
            1 => O::UserValue,
            2 => O::SystemValue,
            _ => return Err(self.bad()),
        };
        let qual = self.node_field("qual")?;
        let target_list = self.list_field("targetList", Reader::target_entry)?;
        self.skip_field("updateColnos")?;
        self.expect("}")?;
        Ok(MergeAction {
            match_kind,
            command,
            override_,
            qual,
            target_list,
        })
    }

    fn target_entry(&mut self) -> Result<TargetEntry> {
        self.expect("{")?;
        self.expect("TARGETENTRY")?;
        let t = TargetEntry {
            expr: *self.expr_field("expr")?,
            resno: self.num("resno")?,
            resname: self.opt_string("resname")?,
            ressortgroupref: self.num("ressortgroupref")?,
            resorigtbl: self.oid("resorigtbl")?,
            resorigcol: self.num("resorigcol")?,
            resjunk: self.boolean("resjunk")?,
        };
        self.expect("}")?;
        Ok(t)
    }

    fn grouping_set(&mut self) -> Result<GroupingSet> {
        use parser::ast::GroupingSetKind as K;
        self.expect("{")?;
        self.expect("GROUPINGSET")?;
        let kind = match self.int("kind")? {
            0 => K::Empty,
            1 => K::Simple,
            2 => K::Rollup,
            3 => K::Cube,
            4 => K::Sets,
            _ => return Err(self.bad()),
        };
        let (content, refs) = if kind == K::Simple {
            (Vec::new(), self.num_list("content")?)
        } else {
            (
                self.list_field("content", Reader::grouping_set)?,
                Vec::new(),
            )
        };
        let location = self.location()?;
        self.expect("}")?;
        Ok(GroupingSet {
            kind,
            content,
            refs,
            location,
        })
    }

    fn row_mark(&mut self) -> Result<RowMark> {
        use parser::ast::{LockClauseStrength as S, LockWaitPolicy as W};
        self.expect("{")?;
        self.expect("ROWMARKCLAUSE")?;
        let rti = self.num("rti")?;
        let strength = match self.num::<u8>("strength")? {
            1 => S::ForKeyShare,
            2 => S::ForShare,
            3 => S::ForNoKeyUpdate,
            4 => S::ForUpdate,
            _ => S::None,
        };
        let wait = match self.num::<u8>("waitPolicy")? {
            1 => W::Skip,
            2 => W::Error,
            _ => W::Block,
        };
        let pushed = self.boolean("pushedDown")?;
        self.expect("}")?;
        Ok(RowMark {
            rti,
            strength,
            wait,
            pushed,
        })
    }

    fn sort_clause(&mut self) -> Result<SortGroupClause> {
        self.expect("{")?;
        self.expect("SORTGROUPCLAUSE")?;
        let tle_sort_group_ref = self.num("tleSortGroupRef")?;
        let eqop = self.oid("eqop")?;
        let sortop = self.oid("sortop")?;
        self.boolean("reverse_sort")?;
        let nulls_first = self.boolean("nulls_first")?;
        self.boolean("hashable")?;
        self.expect("}")?;
        Ok(SortGroupClause {
            tle_sort_group_ref,
            eqop,
            sortop,
            nulls_first,
        })
    }

    fn window_clause(&mut self) -> Result<WindowClause> {
        self.expect("{")?;
        self.expect("WINDOWCLAUSE")?;
        let w = WindowClause {
            name: self.opt_string("name")?,
            refname: self.opt_string("refname")?,
            partition_clause: self.list_field("partitionClause", Reader::sort_clause)?,
            order_clause: self.list_field("orderClause", Reader::sort_clause)?,
            frame_options: self.int("frameOptions")?,
            start_offset: self.node_field("startOffset")?,
            end_offset: self.node_field("endOffset")?,
            start_in_range_func: self.oid("startInRangeFunc")?,
            end_in_range_func: self.oid("endInRangeFunc")?,
            in_range_coll: self.oid("inRangeColl")?,
            in_range_asc: self.boolean("inRangeAsc")?,
            in_range_nulls_first: self.boolean("inRangeNullsFirst")?,
            winref: self.num("winref")?,
            copied_order: self.boolean("copiedOrder")?,
        };
        self.expect("}")?;
        Ok(w)
    }

    fn cte(&mut self) -> Result<CommonTableExpr> {
        self.expect("{")?;
        self.expect("COMMONTABLEEXPR")?;
        let ctename = self.string("ctename")?;
        self.expect(":aliascolnames")?;
        let aliascolnames = self.strings()?;
        let materialized = match self.int("ctematerialized")? {
            0 => CteMaterialize::Default,
            1 => CteMaterialize::Always,
            _ => CteMaterialize::Never,
        };
        self.expect(":ctequery")?;
        let query = self.query()?;
        self.expect(":search_clause")?;
        let search_clause = if self.peek() == Some("<>") {
            self.token();
            None
        } else {
            self.expect("{")?;
            self.expect("CTESEARCHCLAUSE")?;
            self.expect(":search_col_list")?;
            let col_list = self.strings()?;
            let breadth_first = self.boolean("search_breadth_first")?;
            let seq_column = self.string("search_seq_column")?;
            let location = self.location()?;
            self.expect("}")?;
            Some(CteSearchClause {
                col_list,
                breadth_first,
                seq_column,
                location,
            })
        };
        self.expect(":cycle_clause")?;
        let cycle_clause = if self.peek() == Some("<>") {
            self.token();
            None
        } else {
            self.expect("{")?;
            self.expect("CTECYCLECLAUSE")?;
            self.expect(":cycle_col_list")?;
            let col_list = self.strings()?;
            let mark_column = self.string("cycle_mark_column")?;
            let mark_value = self
                .node_field("cycle_mark_value")?
                .ok_or_else(|| self.bad())?;
            let mark_default = self
                .node_field("cycle_mark_default")?
                .ok_or_else(|| self.bad())?;
            let path_column = self.string("cycle_path_column")?;
            let location = self.location()?;
            let cc = CteCycleClause {
                col_list,
                mark_column,
                mark_value,
                mark_default,
                path_column,
                location,
                mark_type: self.oid("cycle_mark_type")?,
                mark_typmod: self.int("cycle_mark_typmod")?,
                mark_collation: self.oid("cycle_mark_collation")?,
                mark_neop: self.oid("cycle_mark_neop")?,
            };
            self.expect("}")?;
            Some(cc)
        };
        self.location()?;
        let recursive = self.boolean("cterecursive")?;
        let refcount = self.num("cterefcount")?;
        self.expect(":ctecolnames")?;
        let colnames = self.strings()?;
        let c = CommonTableExpr {
            ctename,
            materialized,
            recursive,
            refcount,
            query,
            colnames,
            aliascolnames,
            search_clause,
            cycle_clause,
            coltypes: self.num_list("ctecoltypes")?,
            coltypmods: self.num_list("ctecoltypmods")?,
            colcollations: self.num_list("ctecolcollations")?,
        };
        self.expect("}")?;
        Ok(c)
    }

    /// A set operation tree node: `RANGETBLREF` or `SETOPERATIONSTMT`.
    /// The children's coercions (`larg_tlist`/`rarg_tlist`) are left
    /// empty for `rewrite::complete`.
    fn set_op(&mut self) -> Result<SetOpChild> {
        self.expect("{")?;
        let n = match self.token() {
            Some("RANGETBLREF") => SetOpChild::Leaf(self.num("rtindex")?),
            Some("SETOPERATIONSTMT") => {
                let op = match self.int("op")? {
                    1 => SetOpKind::Union,
                    2 => SetOpKind::Intersect,
                    3 => SetOpKind::Except,
                    _ => return Err(self.bad()),
                };
                let all = self.boolean("all")?;
                self.expect(":larg")?;
                let larg = self.set_op()?;
                self.expect(":rarg")?;
                let rarg = self.set_op()?;
                SetOpChild::Op(Box::new(SetOperationStmt {
                    op,
                    all,
                    larg,
                    rarg,
                    col_types: self.num_list("colTypes")?,
                    col_typmods: self.num_list("colTypmods")?,
                    col_collations: self.num_list("colCollations")?,
                    group_clauses: self.list_field("groupClauses", Reader::sort_clause)?,
                    larg_tlist: Vec::new(),
                    rarg_tlist: Vec::new(),
                }))
            }
            _ => return Err(self.bad()),
        };
        self.expect("}")?;
        Ok(n)
    }

    /// `_readQuery`. Fields we have no use for are skipped; ones whose
    /// meaning we don't support must have their default value. Vars of
    /// join range table entries are replaced by what they stand for, as
    /// our analysis leaves them (`flatten_join_alias_vars`).
    fn query(&mut self) -> Result<Query> {
        self.expect("{")?;
        self.expect("QUERY")?;
        let mut utility = false;
        let cmd = match self.int("commandType")? {
            1 => CmdType::Select,
            2 => CmdType::Update,
            3 => CmdType::Insert,
            4 => CmdType::Delete,
            5 => CmdType::Merge,
            // CMD_UTILITY: only NOTIFY, as a rule action
            6 => {
                utility = true;
                CmdType::Select
            }
            7 => {
                self.nothing = true;
                CmdType::Select
            }
            _ => return Err(unsupported("commandType", "1 to 4")),
        };
        let mut q = crate::analyze::empty_query(cmd);
        self.fixed("querySource", "0")?;
        self.boolean("canSetTag")?;
        if utility {
            self.expect(":utilityStmt")?;
            self.expect("{")?;
            self.expect("NOTIFYSTMT")?;
            let conditionname = self.string("conditionname")?;
            let payload = self.opt_string("payload")?;
            self.expect("}")?;
            q.utility = Some(Box::new(parser::ast::NotifyStmt {
                conditionname,
                payload,
            }));
        } else {
            self.fixed("utilityStmt", "<>")?;
        }
        q.result_relation = self.num("resultRelation")?;
        q.has_aggs = self.boolean("hasAggs")?;
        q.has_window_funcs = self.boolean("hasWindowFuncs")?;
        self.boolean("hasTargetSRFs")?;
        self.boolean("hasSubLinks")?;
        q.has_distinct_on = self.boolean("hasDistinctOn")?;
        self.boolean("hasRecursive")?;
        self.fixed("hasModifyingCTE", "false")?;
        self.boolean("hasForUpdate")?;
        self.fixed("hasRowSecurity", "false")?;
        self.boolean("hasGroupRTE")?;
        q.is_return = self.boolean("isReturn")?;
        q.cte_list = self.list_field("cteList", Reader::cte)?;
        let outer_joins = std::mem::take(&mut self.joins);
        let rtable = self.list_field("rtable", Reader::rte)?;
        let mut joins = std::mem::replace(&mut self.joins, outer_joins).into_iter();
        let mut join_cols = std::collections::HashMap::new();
        for (i, (rte, _)) in rtable.iter().enumerate() {
            if matches!(rte.kind, RteKind::Join { .. }) {
                join_cols.extend(joins.next().map(|c| (i + 1, c)));
            }
        }
        self.skip_field("rteperminfos")?;
        self.expect(":jointree")?;
        let mut no_close = true;
        if utility {
            self.expect("<>")?;
        } else {
            self.expect("{")?;
            self.expect("FROMEXPR")?;
            q.jointree.fromlist = self.list_field("fromlist", Reader::join_node)?;
            q.jointree.quals = self.node_field("quals")?;
            no_close = false;
        }
        fn fill(
            n: &mut JoinNode,
            cols: &mut std::collections::HashMap<usize, (usize, Vec<usize>, Vec<usize>)>,
        ) {
            if let JoinNode::Join(j) = n {
                if let Some((m, l, r)) = cols.remove(&j.rtindex) {
                    (j.info.mergedcols, j.info.leftcols, j.info.rightcols) = (m, l, r);
                }
                fill(&mut j.larg, cols);
                fill(&mut j.rarg, cols);
            }
        }
        for n in &mut q.jointree.fromlist {
            fill(n, &mut join_cols);
        }
        if !no_close {
            self.expect("}")?;
        }
        q.merge_action_list = self.list_field("mergeActionList", Reader::merge_action)?;
        q.merge_target_relation = self.num("mergeTargetRelation")?;
        q.merge_join_condition = self.node_field("mergeJoinCondition")?;
        q.target_list = self.list_field("targetList", Reader::target_entry)?;
        self.fixed("override", "0")?;
        q.on_conflict = self.on_conflict()?;
        q.returning_old_alias = self.opt_string("returningOldAlias")?;
        q.returning_new_alias = self.opt_string("returningNewAlias")?;
        q.returning_list = self.list_field("returningList", Reader::target_entry)?;
        q.group_clause = self.list_field("groupClause", Reader::sort_clause)?;
        q.group_distinct = self.boolean("groupDistinct")?;
        q.grouping_sets = self.list_field("groupingSets", Reader::grouping_set)?;
        q.having_qual = self.node_field("havingQual")?;
        q.window_clause = self.list_field("windowClause", Reader::window_clause)?;
        q.distinct_clause = self.list_field("distinctClause", Reader::sort_clause)?;
        q.sort_clause = self.list_field("sortClause", Reader::sort_clause)?;
        q.limit_offset = self.node_field("limitOffset")?;
        q.limit_count = self.node_field("limitCount")?;
        self.expect(":limitOption")?;
        q.limit_with_ties = self.token() == Some("2");
        q.row_marks = self.list_field("rowMarks", Reader::row_mark)?;
        self.expect(":setOperations")?;
        if self.peek() == Some("<>") {
            self.token();
        } else {
            match self.set_op()? {
                SetOpChild::Op(op) => q.set_operations = Some(op),
                SetOpChild::Leaf(_) => return Err(self.bad()),
            }
        }
        self.skip_field("constraintDeps")?;
        self.fixed("withCheckOptions", "<>")?;
        self.int("stmt_location")?;
        self.int("stmt_len")?;
        self.expect("}")?;

        for (i, (mut rte, lateral)) in rtable.into_iter().enumerate() {
            if let RteKind::TableFunc(tf) = &mut rte.kind {
                tf.lateral = lateral;
            }
            q.rtable.push(rte);
            if lateral {
                q.lateral.push(i + 1);
            }
        }
        // parseCheckAggregates adds the GROUP entry last.
        if (q.group_rte()).is_some_and(|(rti, _)| rti != q.rtable.len()) {
            return Err(unsupported("hasGroupRTE", "false"));
        }
        flatten_join_vars(&mut q);
        Ok(q)
    }
}

/// `e`, moved `d` query levels down.
pub(crate) fn level_copy(e: &Expr, d: u32) -> Expr {
    let mut e = e.clone();
    if d > 0 {
        adjust_levels(&mut e, d as i32, 0);
    }
    e
}

/// Replace Vars of `q`'s join range table entries by the join's alias
/// expressions (lower joins come first in the range table).
fn flatten_join_vars(q: &mut Query) {
    let mut joins: Vec<Option<Vec<Expr>>> = vec![None; q.rtable.len() + 1];
    let aliased: Vec<bool> = std::iter::once(false)
        .chain(q.rtable.iter().map(|r| r.alias.is_some()))
        .collect();
    let subst = |joins: &[Option<Vec<Expr>>], v: &Var, d: u32| -> Option<Expr> {
        if v.varlevelsup != d || v.varattno <= 0 {
            return None;
        }
        let j = joins.get(v.varno)?.as_ref()?;
        let mut e = level_copy(j.get(v.varattno as usize - 1)?, d);
        // matches src/backend/optimizer/util/var.c add_nullingrels_if_needed
        // (a stored alias expression is a standard one)
        super::nullingrels::add_nulling(&mut e, d, &v.varnullingrels);
        // A column of an aliased join prints as `alias.col`; a merged
        // FULL JOIN column as the join's column name.
        match &mut e {
            Expr::Var(x) if aliased[v.varno] => x.varsyn = Syn(v.varno, v.varattno, 0),
            Expr::Coalesce(c) => c.syn = Syn(v.varno, v.varattno, d),
            Expr::Func(f) if f.funcformat == parser::ast::CoercionForm::ImplicitCast => {
                f.syn = Syn(v.varno, v.varattno, d)
            }
            _ => {}
        }
        Some(e)
    };
    for i in 0..q.rtable.len() {
        if let RteKind::Join { aliasvars, .. } = &mut q.rtable[i].kind {
            for e in aliasvars.iter_mut() {
                map_vars(e, 0, &mut |v, d| subst(&joins, v, d));
            }
            joins[i + 1] = Some(aliasvars.clone());
        }
    }
    if joins.iter().any(Option::is_some) {
        map_query_vars(q, 0, &mut |v, d| subst(&joins, v, d));
    }
}

/// Replace the Vars in `e` (at query depth `depth`) that `f` gives a
/// replacement for, in sublink subqueries too.
pub(crate) fn map_vars(e: &mut Expr, depth: u32, f: &mut dyn FnMut(&Var, u32) -> Option<Expr>) {
    errors::check_stack_depth_unwind();
    if let Expr::Var(v) = e
        && let Some(n) = f(v, depth)
    {
        *e = n;
        return;
    }
    if let Expr::SubLink(s) = e {
        map_query_vars(&mut s.subselect, depth + 1, f);
    }
    for c in e.children_mut() {
        map_vars(c, depth, f);
    }
}

/// Visit `e` top down (mutably, sublink subqueries too) at query depth
/// `depth`; `f` returns whether to go below the node.
pub(crate) fn map_exprs(e: &mut Expr, depth: u32, f: &mut dyn FnMut(&mut Expr, u32) -> bool) {
    errors::check_stack_depth_unwind();
    if !f(e, depth) {
        return;
    }
    if let Expr::SubLink(s) = e {
        map_query_exprs(&mut s.subselect, depth + 1, f);
    }
    for c in e.children_mut() {
        map_exprs(c, depth, f);
    }
}

/// [`map_exprs`] over every expression of `q` and the queries in it.
pub(crate) fn map_query_exprs(
    q: &mut Query,
    depth: u32,
    f: &mut dyn FnMut(&mut Expr, u32) -> bool,
) {
    for e in q.exprs_mut() {
        map_exprs(e, depth, f);
    }
    for rte in &mut q.rtable {
        match &mut rte.kind {
            RteKind::Subquery(sq) => map_query_exprs(sq, depth + 1, f),
            RteKind::Join { aliasvars, .. } => {
                for e in aliasvars {
                    map_exprs(e, depth, f);
                }
            }
            _ => {}
        }
    }
    for c in &mut q.cte_list {
        map_query_exprs(&mut c.query, depth + 1, f);
    }
}

/// [`map_vars`] over every expression of `q` and the queries in it.
pub(crate) fn map_query_vars(
    q: &mut Query,
    depth: u32,
    f: &mut dyn FnMut(&Var, u32) -> Option<Expr>,
) {
    for e in q.exprs_mut() {
        map_vars(e, depth, f);
    }
    for rte in &mut q.rtable {
        match &mut rte.kind {
            RteKind::Subquery(sq) => map_query_vars(sq, depth + 1, f),
            RteKind::Join { aliasvars, .. } => {
                for e in aliasvars {
                    map_vars(e, depth, f);
                }
            }
            _ => {}
        }
    }
    for c in &mut q.cte_list {
        map_query_vars(&mut c.query, depth + 1, f);
    }
}

#[cfg(test)]
mod tests {
    use super::super::out::{list_to_string, node_to_string};
    use super::*;

    /// Read then write gives back the input.
    fn round_trip(s: &str) {
        let e = string_to_node(s).unwrap_or_else(|e| panic!("{s}: {}", e.message.render()));
        let out = node_to_string(&e);
        // (stock's texts print Datum bytes as signed `char`s; aarch64 Linux prints them unsigned)
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        assert_eq!(out, s);
        assert_eq!(node_to_string(&string_to_node(&out).unwrap()), out);
    }

    /// A Var's outer-join marks round trip.
    #[test]
    fn varnullingrels_round_trip() {
        round_trip(
            "{VAR :varno 2 :varattno 1 :vartype 23 :vartypmod -1 :varcollid 0 :varnullingrels (b 3 5) :varlevelsup 0 :varreturningtype 0 :varnosyn 2 :varattnosyn 1 :location -1}",
        );
    }

    /// RETURNING old/new: `varreturningtype` and `ReturningExpr` round trip.
    #[test]
    fn returning_old_new_round_trip() {
        let var = |t: u8| {
            format!(
                "{{VAR :varno 1 :varattno 2 :vartype 23 :vartypmod -1 :varcollid 0 :varnullingrels (b) :varlevelsup 0 :varreturningtype {t} :varnosyn 1 :varattnosyn 2 :location -1}}"
            )
        };
        round_trip(&var(1));
        round_trip(&var(2));
        round_trip(&format!(
            "{{RETURNINGEXPR :retlevelsup 0 :retold true :retexpr {}}}",
            var(1)
        ));
    }

    #[test]
    fn stock_texts_round_trip() {
        // From a stock 19 cluster (pg_attrdef, pg_constraint).
        round_trip(
            "{OPEXPR :opno 551 :opfuncid 177 :opresulttype 23 :opretset false :opcollid 0 :inputcollid 0 :args ({CONST :consttype 23 :consttypmod -1 :constcollid 0 :constlen 4 :constbyval true :constisnull false :location -1 :constvalue 4 [ 1 0 0 0 0 0 0 0 ]} {CONST :consttype 23 :consttypmod -1 :constcollid 0 :constlen 4 :constbyval true :constisnull false :location -1 :constvalue 4 [ 2 0 0 0 0 0 0 0 ]}) :location -1}",
        );
        round_trip(
            "{CONST :consttype 25 :consttypmod -1 :constcollid 100 :constlen -1 :constbyval false :constisnull false :location -1 :constvalue 5 [ 20 0 0 0 120 ]}",
        );
        round_trip(
            "{FUNCEXPR :funcid 1299 :funcresulttype 1184 :funcretset false :funcvariadic false :funcformat 0 :funccollid 0 :inputcollid 0 :args <> :location -1}",
        );
        round_trip(
            "{FUNCEXPR :funcid 314 :funcresulttype 21 :funcretset false :funcvariadic false :funcformat 2 :funccollid 0 :inputcollid 0 :args ({CONST :consttype 23 :consttypmod -1 :constcollid 0 :constlen 4 :constbyval true :constisnull false :location -1 :constvalue 4 [ -3 -1 -1 -1 -1 -1 -1 -1 ]}) :location -1}",
        );
        round_trip(
            "{FUNCEXPR :funcid 406 :funcresulttype 25 :funcretset false :funcvariadic false :funcformat 2 :funccollid 950 :inputcollid 950 :args ({SQLVALUEFUNCTION :op 10 :type 19 :typmod -1 :location -1}) :location -1}",
        );
        round_trip(
            "{SCALARARRAYOPEXPR :opno 98 :opfuncid 67 :hashfuncid 0 :negfuncid 0 :useOr true :inputcollid 100 :args ({RELABELTYPE :arg {COERCETODOMAINVALUE :typeId 1043 :typeMod 7 :collation 100 :location -1} :resulttype 25 :resulttypmod -1 :resultcollid 100 :relabelformat 2 :location -1} {ARRAYCOERCEEXPR :arg {ARRAYEXPR :array_typeid 1015 :array_collid 100 :element_typeid 1043 :elements ({CONST :consttype 1043 :consttypmod -1 :constcollid 100 :constlen -1 :constbyval false :constisnull false :location -1 :constvalue 7 [ 28 0 0 0 89 69 83 ]} {CONST :consttype 1043 :consttypmod -1 :constcollid 100 :constlen -1 :constbyval false :constisnull false :location -1 :constvalue 6 [ 24 0 0 0 78 79 ]}) :multidims false :list_start -1 :list_end -1 :location -1} :elemexpr {RELABELTYPE :arg {CASETESTEXPR :typeId 1043 :typeMod -1 :collation 0} :resulttype 25 :resulttypmod -1 :resultcollid 100 :relabelformat 2 :location -1} :resulttype 1009 :resulttypmod -1 :resultcollid 100 :coerceformat 2 :location -1}) :location -1}",
        );
        round_trip(
            "{CASEEXPR :casetype 23 :casecollid 0 :arg <> :args ({CASEWHEN :expr {NULLTEST :arg {CONST :consttype 25 :consttypmod -1 :constcollid 100 :constlen -1 :constbyval false :constisnull true :location -1 :constvalue <>} :nulltesttype 0 :argisrow false :location -1} :result {CONST :consttype 23 :consttypmod -1 :constcollid 0 :constlen 4 :constbyval true :constisnull false :location -1 :constvalue 4 [ 1 0 0 0 0 0 0 0 ]} :location -1}) :defresult {CONST :consttype 23 :consttypmod -1 :constcollid 0 :constlen 4 :constbyval true :constisnull true :location -1 :constvalue <>} :location -1}",
        );
        round_trip(
            "{BOOLEXPR :boolop and :args ({VAR :varno 1 :varattno 1 :vartype 16 :vartypmod -1 :varcollid 0 :varnullingrels (b) :varlevelsup 0 :varreturningtype 0 :varnosyn 1 :varattnosyn 1 :location -1} {BOOLEANTEST :arg {VAR :varno 1 :varattno 2 :vartype 16 :vartypmod -1 :varcollid 0 :varnullingrels (b) :varlevelsup 0 :varreturningtype 0 :varnosyn 1 :varattnosyn 2 :location -1} :booltesttype 2 :location -1}) :location -1}",
        );
        round_trip(
            "{CONST :consttype 19 :consttypmod -1 :constcollid 950 :constlen 64 :constbyval false :constisnull false :location -1 :constvalue 64 [ 110 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 ]}",
        );
        let l = "({CONST :consttype 701 :consttypmod -1 :constcollid 0 :constlen 8 :constbyval true :constisnull false :location -1 :constvalue 8 [ 0 0 0 0 0 0 0 0 ]} {CONST :consttype 701 :consttypmod -1 :constcollid 0 :constlen 8 :constbyval true :constisnull false :location -1 :constvalue 8 [ 0 0 0 0 0 0 -16 63 ]})";
        let v = string_to_list(l).unwrap();
        assert_eq!(v[1], {
            let Expr::Const(c) = &v[1] else { panic!() };
            assert_eq!(c.value.as_ref().unwrap().as_f64(), 1.0);
            v[1].clone()
        });
        // (aarch64 Linux prints Datum bytes unsigned)
        if cfg!(not(all(target_os = "linux", target_arch = "aarch64"))) {
            assert_eq!(list_to_string(&v), l);
        }
    }

    #[test]
    fn errors() {
        let e = string_to_node("{WINDOWFUNCRUN :args <>}").unwrap_err();
        assert_eq!(
            e.message.render(),
            "node type WINDOWFUNCRUN is not supported yet"
        );
        let e = string_to_node("{CONST :consttype}").unwrap_err();
        assert!(
            e.message
                .render()
                .starts_with("badly formatted node string")
        );
        assert!(string_to_node("").is_err());
        assert!(string_to_node("{CASETESTEXPR :typeId 1 :typeMod -1 :collation 0} x").is_err());
    }
}
