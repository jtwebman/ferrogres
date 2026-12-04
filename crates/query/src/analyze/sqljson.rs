//! SQL/JSON constructors and `IS JSON`: `transformJson*` of
//! src/backend/parser/parse_expr.c.

use super::{CoercionContext, ParseState};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, CoercionForm, JsonFormatType as Ft, Node};
use storage::Oid;
use types::Datum;
use types::typoid::{BYTEA, JSON, JSONB, TEXT};

const TYPCATEGORY_STRING: u8 = b'S';

pub(super) fn mk_format(t: Ft) -> ast::JsonFormat {
    ast::JsonFormat {
        format_type: t,
        encoding: ast::JsonEncoding::Default,
        location: -1,
    }
}

impl ParseState<'_> {
    /// A call of the built-in function `name` on analyzed arguments
    /// (`makeFuncExpr` with `COERCE_EXPLICIT_CALL`).
    pub(super) fn call_builtin(&self, name: &str, args: Vec<Expr>, location: i32) -> Result<Expr> {
        self.cx.parse_func(&plain_call(name, location), args)
    }

    fn encoding_const(&self, format: Option<&ast::JsonFormat>) -> Result<Expr> {
        use ast::JsonEncoding as E;
        let enc = match format {
            Some(f) if f.format_type != Ft::Default && f.encoding != E::Default => f.encoding,
            _ => E::Utf8,
        };
        let s = match enc {
            E::Utf16 => "UTF16",
            E::Utf32 => "UTF32",
            _ => "UTF8",
        };
        Ok(Expr::Const(Const {
            consttype: types::typoid::NAME,
            consttypmod: -1,
            constcollid: 0,
            constlen: 64,
            value: Some(Datum::from_bytes(types::namein(s))),
            location: Loc(-1),
        }))
    }

    fn bytea_to_text(&self, e: Expr, format: Option<&ast::JsonFormat>, loc: i32) -> Result<Expr> {
        let enc = self.encoding_const(format)?;
        self.call_builtin("convert_from", vec![e, enc], loc)
    }

    /// `transformJsonValueExpr`.
    pub(super) fn transform_json_value_expr(
        &mut self,
        construct: &str,
        ve: &ast::JsonValueExpr,
        default_format: Ft,
        targettype: Oid,
        isarg: bool,
    ) -> Result<Expr> {
        let mut expr = self.transform_expr(&ve.raw_expr)?;
        if expr.typ() == UNKNOWN {
            expr = self.cx.coerce_to_specific_type(expr, TEXT, construct)?;
        }
        let rawexpr = expr.clone();
        let mut exprtype = expr.typ();
        let location = expr.location();
        let typcategory = self.cx.type_category(exprtype);
        let vf = &ve.format;
        #[allow(clippy::needless_late_init)]
        let format;
        if vf.format_type != Ft::Default {
            if vf.encoding != ast::JsonEncoding::Default && exprtype != BYTEA {
                return Err(self.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "JSON ENCODING clause is only allowed for bytea input type"
                    ),
                    vf.location,
                ));
            }
            format = if exprtype == JSON || exprtype == JSONB {
                Ft::Default
            } else {
                vf.format_type
            };
        } else if isarg {
            use types::typoid as t;
            match exprtype {
                t::BOOL
                | t::NUMERIC
                | t::INT2
                | t::INT4
                | t::INT8
                | t::FLOAT4
                | t::FLOAT8
                | t::TEXT
                | t::VARCHAR
                | t::DATE
                | t::TIME
                | t::TIMETZ
                | t::TIMESTAMP
                | t::TIMESTAMPTZ => return Ok(expr),
                _ if typcategory == TYPCATEGORY_STRING => return Ok(expr),
                _ => {}
            }
            format = default_format;
        } else if exprtype == JSON || exprtype == JSONB {
            format = Ft::Default;
        } else {
            format = default_format;
        }

        if format != Ft::Default || (targettype != 0 && exprtype != targettype) {
            let only_allow_cast = targettype != 0;
            if !isarg && !only_allow_cast && exprtype != BYTEA && typcategory != TYPCATEGORY_STRING
            {
                return Err(self.pos(
                    if vf.format_type == Ft::Default {
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "cannot use non-string types with implicit FORMAT JSON clause"
                        )
                    } else {
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "cannot use non-string types with explicit FORMAT JSON clause"
                        )
                    },
                    if vf.location >= 0 {
                        vf.location
                    } else {
                        location
                    },
                ));
            }
            if format == Ft::Json && exprtype == BYTEA {
                expr = self.bytea_to_text(expr, Some(vf), location)?;
                exprtype = TEXT;
            }
            let target = if targettype != 0 {
                targettype
            } else if format == Ft::Jsonb {
                JSONB
            } else {
                JSON
            };
            let coerced = match self.cx.coerce_to_target_type(
                expr.clone(),
                exprtype,
                target,
                -1,
                CoercionContext::Explicit,
                CoercionForm::ExplicitCast,
                location,
            )? {
                Some(c) => c,
                None => {
                    if only_allow_cast {
                        return Err(self.pos(
                            error!(
                                sqlstate::CANNOT_COERCE,
                                "cannot cast type %s to %s",
                                self.cx.format_type(exprtype),
                                self.cx.format_type(target)
                            ),
                            location,
                        ));
                    }
                    let f = if target == JSON {
                        "to_json"
                    } else {
                        "to_jsonb"
                    };
                    self.call_builtin(f, vec![expr.clone()], location)?
                }
            };
            if coerced == expr {
                expr = rawexpr;
            } else {
                expr = Expr::JsonValueExpr(Box::new(JsonValueExpr {
                    raw_expr: rawexpr,
                    formatted_expr: Some(coerced),
                    format: vf.clone(),
                }));
            }
        }
        Ok(expr)
    }

    /// `checkJsonOutputFormat`.
    fn check_json_output_format(
        &self,
        format: &ast::JsonFormat,
        targettype: Oid,
        allow_format_for_non_strings: bool,
    ) -> Result<()> {
        if !allow_format_for_non_strings
            && format.format_type != Ft::Default
            && !matches!(targettype, BYTEA | JSON | JSONB)
            && self.cx.type_category(targettype) != TYPCATEGORY_STRING
        {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot use JSON format with non-string output types"
                ),
                format.location,
            ));
        }
        if format.format_type == Ft::Json {
            let enc = if format.encoding != ast::JsonEncoding::Default {
                format.encoding
            } else {
                ast::JsonEncoding::Utf8
            };
            if targettype != BYTEA && format.encoding != ast::JsonEncoding::Default {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot set JSON encoding for non-bytea output types"
                    ),
                    format.location,
                ));
            }
            if enc != ast::JsonEncoding::Utf8 {
                return Err(self.pos(
                    error!(sqlstate::FEATURE_NOT_SUPPORTED, "unsupported JSON encoding")
                        .hint("Only UTF8 JSON encoding is supported.", vec![]),
                    format.location,
                ));
            }
        }
        Ok(())
    }

    /// `transformJsonOutput`.
    pub(super) fn transform_json_output(
        &self,
        output: Option<&ast::JsonOutput>,
        allow_format: bool,
    ) -> Result<JsonReturning> {
        let Some(o) = output else {
            return Ok(JsonReturning {
                format: mk_format(Ft::Default),
                typid: 0,
                typmod: -1,
            });
        };
        let mut ret = JsonReturning {
            format: o.format.clone(),
            typid: 0,
            typmod: -1,
        };
        (ret.typid, ret.typmod) = self.typename_type_id_and_mod(&o.type_name)?;
        if self
            .cx
            .cat
            .typ(ret.typid)
            .is_some_and(|t| t.typtype == b'p')
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "returning pseudo-types is not supported in SQL/JSON functions"
            ));
        }
        if ret.format.format_type == Ft::Default {
            ret.format.format_type = if ret.typid == JSONB {
                Ft::Jsonb
            } else {
                Ft::Json
            };
        } else {
            self.check_json_output_format(&ret.format, ret.typid, allow_format)?;
        }
        Ok(ret)
    }

    /// `transformJsonConstructorOutput`.
    fn transform_json_constructor_output(
        &self,
        output: Option<&ast::JsonOutput>,
        args: &[Expr],
    ) -> Result<JsonReturning> {
        let mut r = self.transform_json_output(output, true)?;
        if r.typid == 0 {
            if args.iter().any(|a| a.typ() == JSONB) {
                r.typid = JSONB;
                r.format.format_type = Ft::Jsonb;
            } else {
                r.typid = JSON;
                r.format.format_type = Ft::Json;
            }
            r.typmod = -1;
        }
        Ok(r)
    }

    /// `coerceJsonFuncExpr`.
    pub(super) fn coerce_json_func_expr(
        &self,
        expr: Expr,
        r: &JsonReturning,
        report_error: bool,
    ) -> Result<Option<Expr>> {
        let exprtype = expr.typ();
        if r.typid == 0 || r.typid == exprtype {
            return Ok(Some(expr));
        }
        let mut location = expr.location();
        if location < 0 {
            location = r.format.location;
        }
        if r.format.format_type == Ft::Json && r.typid == BYTEA {
            let texpr = self
                .cx
                .coerce_to_specific_type(expr, TEXT, "JSON_FUNCTION")?;
            let enc = self.encoding_const(Some(&r.format))?;
            return self
                .call_builtin("convert_to", vec![texpr, enc], location)
                .map(Some);
        }
        let res = self.cx.coerce_to_target_type(
            expr,
            exprtype,
            r.typid,
            r.typmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            location,
        )?;
        if res.is_none() && report_error {
            return Err(self.pos(
                error!(
                    sqlstate::CANNOT_COERCE,
                    "cannot cast type %s to %s",
                    self.cx.format_type(exprtype),
                    self.cx.format_type(r.typid)
                ),
                location,
            ));
        }
        Ok(res)
    }

    /// `makeJsonConstructorExpr`.
    #[allow(clippy::too_many_arguments)]
    fn make_json_constructor_expr(
        &self,
        ctype: JsonCtorType,
        args: Vec<Expr>,
        func: Option<Expr>,
        returning: JsonReturning,
        unique: bool,
        absent_on_null: bool,
        location: i32,
    ) -> Result<Expr> {
        let placeholder = Expr::CaseTest(CaseTestExpr {
            type_id: match &func {
                Some(f) => f.typ(),
                None if returning.format.format_type == Ft::Jsonb => JSONB,
                None => JSON,
            },
            type_mod: func.as_ref().map_or(-1, Expr::typmod),
            collation: func.as_ref().map_or(0, Expr::collation),
        });
        let coercion = self
            .coerce_json_func_expr(placeholder.clone(), &returning, true)?
            .filter(|c| *c != placeholder);
        Ok(Expr::JsonConstructor(Box::new(JsonConstructorExpr {
            ctype,
            args,
            func,
            coercion,
            returning,
            absent_on_null,
            unique,
            orig_query: None,
            format: None,
            location: Loc(location),
        })))
    }

    /// `transformJsonObjectConstructor`.
    pub(super) fn transform_json_object_constructor(
        &mut self,
        ctor: &ast::JsonObjectConstructor,
    ) -> Result<Expr> {
        let mut args = Vec::new();
        for kv in &ctor.exprs {
            args.push(self.transform_expr(&kv.key)?);
            args.push(self.transform_json_value_expr(
                "JSON_OBJECT()",
                &kv.value,
                Ft::Default,
                0,
                false,
            )?);
        }
        let r = self.transform_json_constructor_output(ctor.output.as_ref(), &args)?;
        self.make_json_constructor_expr(
            JsonCtorType::Object,
            args,
            None,
            r,
            ctor.unique,
            ctor.absent_on_null,
            ctor.location,
        )
    }

    /// `transformJsonArrayConstructor`.
    pub(super) fn transform_json_array_constructor(
        &mut self,
        ctor: &ast::JsonArrayConstructor,
    ) -> Result<Expr> {
        let mut args = Vec::new();
        for v in &ctor.exprs {
            args.push(self.transform_json_value_expr("JSON_ARRAY()", v, Ft::Default, 0, false)?);
        }
        let r = self.transform_json_constructor_output(ctor.output.as_ref(), &args)?;
        self.make_json_constructor_expr(
            JsonCtorType::Array,
            args,
            None,
            r,
            false,
            ctor.absent_on_null,
            ctor.location,
        )
    }

    /// `transformJsonArrayQueryConstructor`:
    /// `COALESCE((SELECT JSON_ARRAYAGG(a) FROM (query) q(a)), '[]')`.
    pub(super) fn transform_json_array_query_constructor(
        &mut self,
        ctor: &ast::JsonArrayQueryConstructor,
    ) -> Result<Expr> {
        let loc = ctor.location;
        let sublink = |select: ast::SelectStmt| ast::SubLink {
            sub_link_type: ast::SubLinkType::Expr,
            testexpr: None,
            oper_name: vec![],
            subselect: select,
            location: loc,
        };
        // Validates that the query has a single column.
        let orig = match self.transform_sub_link(&sublink(ctor.query.clone()), None)? {
            Expr::SubLink(s) => Some(s.subselect),
            _ => None,
        };
        let colref = Node::ColumnRef(ast::ColumnRef {
            fields: vec![
                ast::ColumnField::String("q".into()),
                ast::ColumnField::String("a".into()),
            ],
            location: loc,
        });
        let agg = Node::JsonArrayAgg(Box::new(ast::JsonArrayAgg {
            constructor: ast::JsonAggConstructor {
                output: ctor.output.clone(),
                agg_filter: None,
                agg_order: vec![],
                over: None,
                location: loc,
            },
            arg: ast::JsonValueExpr {
                raw_expr: colref,
                format: ctor.format.clone(),
            },
            absent_on_null: ctor.absent_on_null,
        }));
        let select = ast::SelectStmt {
            target_list: vec![ast::ResTarget {
                name: None,
                indirection: vec![],
                val: Some(agg),
                location: loc,
            }],
            from_clause: vec![ast::TableRef::RangeSubselect(Box::new(
                ast::RangeSubselect {
                    lateral: false,
                    subquery: ctor.query.clone(),
                    alias: Some(ast::Alias {
                        aliasname: "q".into(),
                        colnames: vec!["a".into()],
                    }),
                },
            ))],
            ..Default::default()
        };
        let exec_expr = self.transform_sub_link(&sublink(select), None)?;
        let rt = exec_expr.typ();
        let empty = if rt == JSONB {
            types::jsonb::to_datum(&types::jsonb::Jv::Array(vec![]))?
        } else {
            Datum::from_bytes(b"[]".to_vec())
        };
        let len = self.cx.cat.typ(rt).map_or(-1, |t| t.typlen);
        let coll = exec_expr.collation();
        let typmod = exec_expr.typmod();
        // The input function enforces the length of varchar(n) and char(n).
        if typmod >= 4
            && (rt == types::typoid::VARCHAR || rt == types::typoid::BPCHAR)
            && typmod - 4 < 2
        {
            return Err(error!(
                sqlstate::STRING_DATA_RIGHT_TRUNCATION,
                "value too long for type %s(%d)",
                if rt == types::typoid::VARCHAR {
                    "character varying"
                } else {
                    "character"
                },
                typmod - 4
            ));
        }
        let coalesce = Expr::Coalesce(CoalesceExpr {
            coalescetype: rt,
            coalescecollid: coll,
            args: vec![
                exec_expr,
                Expr::Const(Const {
                    consttype: rt,
                    consttypmod: typmod,
                    constcollid: coll,
                    constlen: len,
                    value: Some(empty),
                    location: Loc(-1),
                }),
            ],
            location: Loc(loc),
            syn: Default::default(),
        });
        // The aggregate already produced the RETURNING type.
        let mut r = self.transform_json_output(ctor.output.as_ref(), true)?;
        if r.typid == 0 {
            r.typid = rt;
            r.format.format_type = if rt == JSONB { Ft::Jsonb } else { Ft::Json };
        }
        let mut e = self.make_json_constructor_expr(
            JsonCtorType::ArrayQuery,
            vec![],
            Some(coalesce),
            r,
            false,
            ctor.absent_on_null,
            loc,
        )?;
        if let Expr::JsonConstructor(c) = &mut e {
            c.orig_query = orig;
            c.format = Some(ctor.format.clone());
        }
        Ok(e)
    }

    /// `transformJsonAggConstructor` + `transformJsonObjectAgg` /
    /// `transformJsonArrayAgg`: the aggregate is a call of
    /// json[b]_[object_]agg[_unique][_strict].
    #[allow(clippy::too_many_arguments)]
    fn transform_json_agg(
        &mut self,
        agg_ctor: &ast::JsonAggConstructor,
        returning: JsonReturning,
        args: Vec<Expr>,
        object: bool,
        ctype: JsonCtorType,
        unique: bool,
        absent_on_null: bool,
    ) -> Result<Expr> {
        let jb = returning.format.format_type == Ft::Jsonb;
        let name = format!(
            "{}_{}{}{}",
            if jb { "jsonb" } else { "json" },
            if object { "object_agg" } else { "agg" },
            if unique { "_unique" } else { "" },
            if absent_on_null { "_strict" } else { "" },
        );
        let mut fc = plain_call(&name, agg_ctor.location);
        fc.agg_order = agg_ctor.agg_order.clone();
        fc.over = agg_ctor.over.clone();
        let filter = self.transform_where_clause(agg_ctor.agg_filter.as_ref(), "FILTER")?;
        let node = match self.cx.parse_func(&fc, args)? {
            Expr::Aggref(mut a) => {
                a.aggfilter = filter;
                self.transform_aggregate_call(*a, &fc)?
            }
            Expr::WindowFunc(mut w) => {
                w.aggfilter = filter;
                if !fc.agg_order.is_empty() {
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "aggregate ORDER BY is not implemented for window functions"
                        ),
                        agg_ctor.location,
                    ));
                }
                let over = fc.over.as_deref().expect("OVER");
                self.transform_window_func_call(*w, over)?
            }
            _ => unreachable!("json aggregate"),
        };
        self.make_json_constructor_expr(
            ctype,
            vec![],
            Some(node),
            returning,
            unique,
            absent_on_null,
            agg_ctor.location,
        )
    }

    /// `transformJsonObjectAgg`.
    pub(super) fn transform_json_object_agg(&mut self, agg: &ast::JsonObjectAgg) -> Result<Expr> {
        let key = self.transform_expr(&agg.arg.key)?;
        let val = self.transform_json_value_expr(
            "JSON_OBJECTAGG()",
            &agg.arg.value,
            Ft::Default,
            0,
            false,
        )?;
        let args = vec![key, val];
        let r = self.transform_json_constructor_output(agg.constructor.output.as_ref(), &args)?;
        self.transform_json_agg(
            &agg.constructor,
            r,
            args,
            true,
            JsonCtorType::ObjectAgg,
            agg.unique,
            agg.absent_on_null,
        )
    }

    /// `transformJsonArrayAgg`.
    pub(super) fn transform_json_array_agg(&mut self, agg: &ast::JsonArrayAgg) -> Result<Expr> {
        let arg =
            self.transform_json_value_expr("JSON_ARRAYAGG()", &agg.arg, Ft::Default, 0, false)?;
        let args = vec![arg];
        let r = self.transform_json_constructor_output(agg.constructor.output.as_ref(), &args)?;
        self.transform_json_agg(
            &agg.constructor,
            r,
            args,
            false,
            JsonCtorType::ArrayAgg,
            false,
            agg.absent_on_null,
        )
    }

    /// `transformJsonParseArg`: the document as text, json or jsonb.
    fn transform_json_parse_arg(
        &mut self,
        jsexpr: &Node,
        format: &ast::JsonFormat,
    ) -> Result<(Expr, Oid)> {
        let raw = self.transform_expr(jsexpr)?;
        let mut expr = raw.clone();
        let mut exprtype = self.cx.cat.base_type(expr.typ());
        if exprtype == BYTEA {
            let loc = expr.location();
            expr = self.bytea_to_text(raw.clone(), Some(format), loc)?;
            exprtype = TEXT;
            expr = Expr::JsonValueExpr(Box::new(JsonValueExpr {
                raw_expr: raw,
                formatted_expr: Some(expr),
                format: format.clone(),
            }));
        } else {
            if exprtype == UNKNOWN || self.cx.type_category(exprtype) == TYPCATEGORY_STRING {
                let loc = expr.location();
                expr = match self.cx.coerce_to_target_type(
                    expr,
                    exprtype,
                    TEXT,
                    -1,
                    CoercionContext::Implicit,
                    CoercionForm::ImplicitCast,
                    -1,
                )? {
                    Some(e) => e,
                    None => {
                        return Err(self.pos(
                            error!(
                                sqlstate::CANNOT_COERCE,
                                "cannot cast type %s to %s",
                                self.cx.format_type(exprtype),
                                self.cx.format_type(TEXT)
                            ),
                            loc,
                        ));
                    }
                };
                exprtype = TEXT;
            }
            if format.encoding != ast::JsonEncoding::Default {
                return Err(self.pos(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot use JSON FORMAT ENCODING clause for non-bytea input types"
                    ),
                    format.location,
                ));
            }
        }
        Ok((expr, exprtype))
    }

    /// `transformJsonIsPredicate`.
    pub(super) fn transform_json_is_predicate(&mut self, p: &ast::JsonIsPredicate) -> Result<Expr> {
        let (expr, exprtype) = self.transform_json_parse_arg(&p.expr, &p.format)?;
        if !matches!(exprtype, TEXT | JSON | JSONB) {
            return Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "cannot use type %s in IS JSON predicate",
                    self.cx.format_type(expr.typ())
                ),
                expr.location(),
            ));
        }
        Ok(Expr::JsonIsPredicate(Box::new(JsonIsPredicate {
            expr,
            item_type: p.item_type,
            unique_keys: p.unique_keys,
            expr_base_type: exprtype,
            location: Loc(p.location),
        })))
    }

    /// `transformJsonReturning`.
    fn transform_json_returning(
        &self,
        output: Option<&ast::JsonOutput>,
        fname: &str,
    ) -> Result<JsonReturning> {
        let Some(o) = output else {
            return Ok(JsonReturning {
                format: mk_format(Ft::Json),
                typid: JSON,
                typmod: -1,
            });
        };
        let r = self.transform_json_output(Some(o), false)?;
        if r.typid != JSON && r.typid != JSONB {
            return Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "cannot use type %s in RETURNING clause of %s",
                    self.cx.format_type(r.typid),
                    fname
                )
                .hint("Try returning json or jsonb.", vec![]),
                o.type_name.location,
            ));
        }
        Ok(r)
    }

    /// `transformJsonParseExpr`.
    pub(super) fn transform_json_parse_expr(&mut self, j: &ast::JsonParseExpr) -> Result<Expr> {
        let r = self.transform_json_returning(j.output.as_ref(), "JSON()")?;
        let arg = if j.unique_keys {
            let (arg, ty) = self.transform_json_parse_arg(&j.expr.raw_expr, &j.expr.format)?;
            if ty != TEXT {
                return Err(self.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "cannot use non-string types with WITH UNIQUE KEYS clause"
                    ),
                    j.location,
                ));
            }
            arg
        } else {
            self.transform_json_value_expr("JSON()", &j.expr, Ft::Json, r.typid, false)?
        };
        self.make_json_constructor_expr(
            JsonCtorType::Parse,
            vec![arg],
            None,
            r,
            j.unique_keys,
            false,
            j.location,
        )
    }

    /// `transformJsonScalarExpr`.
    pub(super) fn transform_json_scalar_expr(&mut self, j: &ast::JsonScalarExpr) -> Result<Expr> {
        let mut arg = self.transform_expr(&j.expr)?;
        let r = self.transform_json_returning(j.output.as_ref(), "JSON_SCALAR()")?;
        if arg.typ() == UNKNOWN {
            arg = self.cx.coerce_to_specific_type(arg, TEXT, "JSON_SCALAR")?;
        }
        self.make_json_constructor_expr(
            JsonCtorType::Scalar,
            vec![arg],
            None,
            r,
            false,
            false,
            j.location,
        )
    }

    /// `transformJsonSerializeExpr`.
    pub(super) fn transform_json_serialize_expr(
        &mut self,
        j: &ast::JsonSerializeExpr,
    ) -> Result<Expr> {
        let arg =
            self.transform_json_value_expr("JSON_SERIALIZE()", &j.expr, Ft::Json, 0, false)?;
        let r = if j.output.is_some() {
            let r = self.transform_json_output(j.output.as_ref(), true)?;
            if r.typid != BYTEA && self.cx.type_category(r.typid) != TYPCATEGORY_STRING {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "cannot use type %s in RETURNING clause of %s",
                    self.cx.format_type(r.typid),
                    "JSON_SERIALIZE()"
                )
                .hint("Try returning a string type or bytea.", vec![]));
            }
            r
        } else {
            JsonReturning {
                format: mk_format(Ft::Json),
                typid: TEXT,
                typmod: -1,
            }
        };
        self.make_json_constructor_expr(
            JsonCtorType::Serialize,
            vec![arg],
            None,
            r,
            false,
            false,
            j.location,
        )
    }
}

fn plain_call(name: &str, location: i32) -> ast::FuncCall {
    ast::FuncCall {
        funcname: vec!["pg_catalog".into(), name.into()],
        args: vec![],
        agg_order: vec![],
        agg_filter: None,
        over: None,
        ignore_nulls: 0,
        agg_within_group: false,
        agg_star: false,
        agg_distinct: false,
        func_variadic: false,
        funcformat: CoercionForm::ExplicitCall,
        location,
    }
}
