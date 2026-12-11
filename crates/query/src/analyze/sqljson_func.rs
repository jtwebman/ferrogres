//! JSON_EXISTS / JSON_QUERY / JSON_VALUE: `transformJsonFuncExpr`,
//! `transformJsonBehavior` and friends of src/backend/parser/parse_expr.c.

use super::sqljson::mk_format;
use super::{CoercionContext, ParseState};
use crate::nodes::*;
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{
    self, JsonBehaviorType as B, JsonExprOp as Op, JsonFormatType as Ft, JsonWrapper,
};
use types::Datum;
use types::typoid::{BOOL, INT4, JSONB, JSONPATH, TEXT};

fn has_var(e: &Expr) -> bool {
    matches!(e, Expr::Var(_)) || e.children().into_iter().any(has_var)
}

fn returns_set(e: &Expr) -> bool {
    matches!(e, Expr::Func(f) if f.funcretset) || e.children().into_iter().any(returns_set)
}

fn behavior_const(btype: B, loc: i32) -> Expr {
    let jsonb = |s: &str| {
        let v = types::jsonb::parse(s, false, 2048, "UTF8").expect("literal");
        Datum::from_bytes(types::jsonb::encode(&v).expect("literal"))
    };
    let (typ, len, val) = match btype {
        B::EmptyArray => (JSONB, -1, Some(jsonb("[]"))),
        B::EmptyObject => (JSONB, -1, Some(jsonb("{}"))),
        B::True => (BOOL, 1, Some(Datum::from_bool(true))),
        B::False => (BOOL, 1, Some(Datum::from_bool(false))),
        _ => (INT4, 4, None),
    };
    Expr::Const(Const {
        consttype: typ,
        consttypmod: -1,
        constcollid: 0,
        constlen: len,
        value: val,
        location: Loc(loc),
    })
}

impl ParseState<'_> {
    fn behavior_error(
        &self,
        what: &str,
        column: Option<&str>,
        detail: (&'static str, Vec<errors::Arg>),
        loc: i32,
    ) -> PgError {
        let e = match column {
            None => error!(sqlstate::SYNTAX_ERROR, "invalid %s behavior", what),
            Some(c) => error!(
                sqlstate::SYNTAX_ERROR,
                "invalid %s behavior for column \"%s\"", what, c
            ),
        };
        self.pos(e.detail(detail.0, detail.1), loc)
    }

    /// The behavior checks at the top of `transformJsonFuncExpr`.
    fn check_json_behaviors(&self, f: &ast::JsonFuncExpr) -> Result<()> {
        let col = f.column_name.as_deref();
        let each = [("ON EMPTY", &f.on_empty), ("ON ERROR", &f.on_error)];
        match f.op {
            Op::Query => {
                for (what, b) in each {
                    if let Some(b) = b
                        && !matches!(
                            b.btype,
                            B::Error
                                | B::Null
                                | B::Empty
                                | B::EmptyArray
                                | B::EmptyObject
                                | B::Default
                        )
                    {
                        let detail = if col.is_none() {
                            (
                                "Only ERROR, NULL, EMPTY ARRAY, EMPTY OBJECT, or DEFAULT expression is allowed in %s for %s.",
                                errors::args![what, "JSON_QUERY()"],
                            )
                        } else {
                            (
                                "Only ERROR, NULL, EMPTY ARRAY, EMPTY OBJECT, or DEFAULT expression is allowed in %s for formatted columns.",
                                errors::args![what],
                            )
                        };
                        return Err(self.behavior_error(what, col, detail, b.location));
                    }
                }
            }
            Op::Value => {
                for (what, b) in each {
                    if let Some(b) = b
                        && !matches!(b.btype, B::Error | B::Null | B::Default)
                    {
                        let detail = if col.is_none() {
                            (
                                "Only ERROR, NULL, or DEFAULT expression is allowed in %s for %s.",
                                errors::args![what, "JSON_VALUE()"],
                            )
                        } else {
                            (
                                "Only ERROR, NULL, or DEFAULT expression is allowed in %s for scalar columns.",
                                errors::args![what],
                            )
                        };
                        return Err(self.behavior_error(what, col, detail, b.location));
                    }
                }
            }
            Op::Exists => {
                if let Some(b) = &f.on_error
                    && !matches!(b.btype, B::Error | B::True | B::False | B::Unknown)
                {
                    let detail = if col.is_none() {
                        (
                            "Only ERROR, TRUE, FALSE, or UNKNOWN is allowed in %s for %s.",
                            errors::args!["ON ERROR", "JSON_EXISTS()"],
                        )
                    } else {
                        (
                            "Only ERROR, TRUE, FALSE, or UNKNOWN is allowed in %s for EXISTS columns.",
                            errors::args!["ON ERROR"],
                        )
                    };
                    return Err(self.behavior_error("ON ERROR", col, detail, b.location));
                }
            }
            Op::Table => {}
        }
        Ok(())
    }

    /// `transformJsonBehavior`.
    fn transform_json_behavior(
        &mut self,
        collation: types::Oid,
        behavior: Option<&ast::JsonBehavior>,
        default_behavior: B,
        returning: &JsonReturning,
    ) -> Result<JsonBehavior> {
        let mut btype = default_behavior;
        let mut expr: Option<Expr> = None;
        let mut coerce_at_runtime = false;
        let mut location = -1;
        if let Some(b) = behavior {
            btype = b.btype;
            location = b.location;
            if btype == B::Default {
                let e = self.transform_expr(b.expr.as_ref().expect("DEFAULT expr"))?;
                fn valid(e: &Expr) -> bool {
                    match e {
                        Expr::Const(_) | Expr::Func(_) | Expr::Op(_) => true,
                        Expr::ArrayCoerce(a) => valid(&a.arg),
                        Expr::CoerceViaIO(_)
                        | Expr::CoerceToDomain(_)
                        | Expr::Relabel(_)
                        | Expr::Collate(_) => e.children().into_iter().all(valid),
                        _ => false,
                    }
                }
                let loc = e.location();
                if !valid(&e) {
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "can only specify a constant, non-aggregate function, or operator expression for DEFAULT"
                        ),
                        loc,
                    ));
                }
                if has_var(&e) {
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "DEFAULT expression must not contain column references"
                        ),
                        loc,
                    ));
                }
                if returns_set(&e) {
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "DEFAULT expression must not return a set"
                        ),
                        loc,
                    ));
                }
                let mut exprcoll = e.collation();
                if exprcoll == 0 {
                    exprcoll = self.cx.cat.typ(e.typ()).map_or(0, |t| t.typcollation);
                }
                if collation != 0 && exprcoll != 0 && collation != exprcoll {
                    // get_collation_name: the bare name
                    let name = |c| {
                        (self.cx.cat.collation(c)).map_or(String::new(), |c| c.collname.clone())
                    };
                    return Err(self.pos(
                        error!(
                            sqlstate::COLLATION_MISMATCH,
                            "collation of DEFAULT expression conflicts with RETURNING clause"
                        )
                        .detail(
                            "\"%s\" versus \"%s\"",
                            errors::args![name(exprcoll), name(collation)],
                        ),
                        loc,
                    ));
                }
                expr = Some(e);
            }
        }
        if expr.is_none() && btype != B::Error {
            expr = Some(behavior_const(btype, location));
        }
        let is_null_const = |e: &Expr| matches!(e, Expr::Const(c) if c.value.is_none());
        if let Some(e) = expr.take() {
            let et = e.typ();
            if et != returning.typid || (returning.typmod >= 0 && !is_null_const(&e)) {
                let isnull = is_null_const(&e);
                if isnull
                    || et == JSONB
                    || (et == BOOL && self.cx.cat.base_type(returning.typid) != INT4)
                {
                    coerce_at_runtime = true;
                    expr = Some(if et == BOOL {
                        let v = if btype == B::True { "true" } else { "false" };
                        let jv = types::jsonb::parse(v, false, 2048, "UTF8")?;
                        Expr::Const(Const {
                            consttype: JSONB,
                            consttypmod: -1,
                            constcollid: 0,
                            constlen: -1,
                            value: Some(Datum::from_bytes(types::jsonb::encode(&jv)?)),
                            location: Loc(-1),
                        })
                    } else {
                        e
                    });
                } else {
                    let cat = self.cx.type_category(returning.typid);
                    let ctx = if cat == b'S' || cat == b'V' {
                        CoercionContext::Assignment
                    } else {
                        CoercionContext::Explicit
                    };
                    let eloc = e.location();
                    let coerced = self.cx.coerce_to_target_type(
                        e,
                        et,
                        returning.typid,
                        returning.typmod,
                        ctx,
                        ast::CoercionForm::ExplicitCast,
                        location,
                    )?;
                    let Some(c) = coerced else {
                        let mut err = error!(
                            sqlstate::CANNOT_COERCE,
                            "cannot cast behavior expression of type %s to %s",
                            self.cx.format_type(et),
                            self.cx.format_type(returning.typid)
                        );
                        if btype == B::Default {
                            err = err.hint(
                                "You will need to explicitly cast the expression to type %s.",
                                errors::args![self.cx.format_type(returning.typid)],
                            );
                        }
                        return Err(self.pos(err, eloc));
                    };
                    expr = Some(c);
                }
            } else {
                expr = Some(e);
            }
        }
        Ok(JsonBehavior {
            btype,
            expr,
            coerce: coerce_at_runtime,
            location: Loc(location),
        })
    }

    /// `transformJsonFuncExpr`.
    pub(super) fn transform_json_func_expr(&mut self, func: &ast::JsonFuncExpr) -> Result<Expr> {
        self.transform_json_func_expr_ctx(func, None)
    }

    /// With `ctx`, the already transformed context item (JSON_TABLE's row pattern).
    pub(super) fn transform_json_func_expr_ctx(
        &mut self,
        func: &ast::JsonFuncExpr,
        ctx: Option<Expr>,
    ) -> Result<Expr> {
        let (func_name, default_format) = match func.op {
            Op::Exists => ("JSON_EXISTS", Ft::Default),
            Op::Query => ("JSON_QUERY", Ft::Jsonb),
            Op::Value => ("JSON_VALUE", Ft::Default),
            Op::Table => ("JSON_TABLE", Ft::Jsonb),
        };
        if let Some(o) = &func.output
            && func.op != Op::Query
        {
            let f = &o.format;
            if f.format_type != Ft::Default || f.encoding != ast::JsonEncoding::Default {
                return Err(self.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "cannot specify FORMAT JSON in RETURNING clause of %s()", func_name
                    ),
                    f.location,
                ));
            }
        }
        if func.op == Op::Query
            && func.quotes == ast::JsonQuotes::Omit
            && matches!(
                func.wrapper,
                JsonWrapper::Conditional | JsonWrapper::Unconditional
            )
        {
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "SQL/JSON QUOTES behavior must not be specified when WITH WRAPPER is used"
                ),
                func.location,
            ));
        }
        self.check_json_behaviors(func)?;

        let formatted_expr = match ctx {
            Some(e) => e,
            None => self.transform_json_value_expr(
                func_name,
                &func.context_item,
                default_format,
                JSONB,
                false,
            )?,
        };
        let path_spec = self.transform_expr(&func.pathspec)?;
        let pathspec_type = path_spec.typ();
        let pathspec_loc = path_spec.location();
        let Some(path_spec) = self.cx.coerce_to_target_type(
            path_spec,
            pathspec_type,
            JSONPATH,
            -1,
            CoercionContext::Explicit,
            ast::CoercionForm::ImplicitCast,
            pathspec_loc,
        )?
        else {
            return Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "JSON path expression must be of type %s, not of type %s",
                    "jsonpath",
                    self.cx.format_type(pathspec_type)
                ),
                pathspec_loc,
            ));
        };
        let (passing_names, passing_values) =
            self.transform_json_passing_args(func_name, Ft::Jsonb, &func.passing)?;

        let mut returning = self.transform_json_output(func.output.as_ref(), false)?;
        let typcoll = |s: &Self, t| s.cx.cat.typ(t).map_or(0, |t| t.typcollation);
        let collation;
        let mut use_io = false;
        let mut use_json = false;
        let mut omit_quotes = false;
        let mut wrapper = JsonWrapper::Unspec;
        let (mut on_empty, on_error);
        match func.op {
            Op::Exists => {
                if returning.typid == 0 {
                    returning.typid = BOOL;
                    returning.typmod = -1;
                }
                if returning.typid != BOOL {
                    use_json = true;
                }
                collation = typcoll(self, returning.typid);
                on_empty = None;
                on_error =
                    self.transform_json_behavior(0, func.on_error.as_ref(), B::False, &returning)?;
            }
            Op::Query => {
                if returning.typid == 0 {
                    returning.typid = JSONB;
                    returning.typmod = -1;
                }
                collation = typcoll(self, returning.typid);
                omit_quotes = func.quotes == ast::JsonQuotes::Omit;
                wrapper = func.wrapper;
                if returning.typid != JSONB || omit_quotes {
                    use_json = true;
                }
                on_empty = Some(self.transform_json_behavior(
                    collation,
                    func.on_empty.as_ref(),
                    B::Null,
                    &returning,
                )?);
                on_error = self.transform_json_behavior(
                    collation,
                    func.on_error.as_ref(),
                    B::Null,
                    &returning,
                )?;
            }
            Op::Value => {
                if returning.typid == 0 {
                    returning.typid = TEXT;
                    returning.typmod = -1;
                }
                collation = typcoll(self, returning.typid);
                returning.format = mk_format(Ft::Default);
                omit_quotes = true;
                if returning.typid != TEXT {
                    let domain_with_checks = self
                        .cx
                        .cat
                        .typ(returning.typid)
                        .is_some_and(|t| t.typtype == b'd')
                        && crate::exec::expr::domain_constraints(self.cx.cat, returning.typid)
                            .is_ok_and(|(nn, cs)| nn || !cs.is_empty());
                    if domain_with_checks {
                        use_json = true;
                    } else {
                        use_io = true;
                    }
                }
                on_empty = Some(self.transform_json_behavior(
                    collation,
                    func.on_empty.as_ref(),
                    B::Null,
                    &returning,
                )?);
                on_error = self.transform_json_behavior(
                    collation,
                    func.on_error.as_ref(),
                    B::Null,
                    &returning,
                )?;
            }
            Op::Table => {
                if returning.typid == 0 {
                    returning.typid = formatted_expr.typ();
                    returning.typmod = -1;
                }
                collation = typcoll(self, returning.typid);
                on_empty = None;
                on_error = self.transform_json_behavior(
                    collation,
                    func.on_error.as_ref(),
                    B::EmptyArray,
                    &returning,
                )?;
            }
        }
        let _ = &mut on_empty;
        Ok(Expr::JsonExpr(Box::new(JsonExpr {
            op: func.op,
            column_name: func.column_name.clone(),
            formatted_expr,
            format: func.context_item.format.clone(),
            path_spec,
            passing_names,
            passing_values,
            returning,
            on_empty,
            on_error: Some(on_error),
            use_io_coercion: use_io,
            use_json_coercion: use_json,
            wrapper,
            omit_quotes,
            collation,
            location: Loc(func.location),
        })))
    }

    /// `transformJsonPassingArgs`.
    pub(super) fn transform_json_passing_args(
        &mut self,
        construct: &str,
        format: Ft,
        args: &[ast::JsonArgument],
    ) -> Result<(Vec<String>, Vec<Expr>)> {
        let mut names = Vec::new();
        let mut vals = Vec::new();
        for a in args {
            vals.push(self.transform_json_value_expr(construct, &a.val, format, 0, true)?);
            names.push(a.name.clone());
        }
        Ok((names, vals))
    }
}
