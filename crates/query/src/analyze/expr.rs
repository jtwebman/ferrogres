//! Expressions: src/backend/parser/parse_expr.c (and make_const from
//! parse_node.c, typename handling from parse_type.c).

use super::coerce::CoercionContext;
use super::{ParseState, not_supported};
use crate::exec::typeio::oid::{INT2VECTOR, NUMERIC, OIDVECTOR, UNKNOWN};
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, AExprKind, BoolExprType, CoercionForm, Node};
use storage::Oid;
use types::Datum;
use types::typoid::{BOOL, INT4, INT8, TEXT};

const MAX_ATTR_SIZE: i32 = 10 * 1024 * 1024;
const INT2ARRAY: Oid = 1005;
const OIDARRAY: Oid = 1028;

impl ParseState<'_> {
    /// `transformColumnRef` with the parameter hooks' say.
    pub(super) fn transform_column_ref_hooked(&self, c: &ast::ColumnRef) -> Result<Expr> {
        let Some(h) = self.cx.params else {
            return self.transform_column_ref(c);
        };
        if let Some(e) = h.pre_column_ref(self.cx, c)? {
            return Ok(e);
        }
        match self.transform_column_ref(c) {
            Ok(e) => Ok(h.post_column_ref(self.cx, c, Some(&e))?.unwrap_or(e)),
            Err(e)
                if matches!(
                    e.code,
                    sqlstate::UNDEFINED_COLUMN | sqlstate::UNDEFINED_TABLE
                ) =>
            {
                if let Some(p) = h.post_column_ref(self.cx, c, None)? {
                    return Ok(p);
                }
                // A field of a composite parameter: if there's no such
                // field, the original error stands.
                match h.param_field(self.cx, c) {
                    Some((p, f)) => self.field_select(p, &f, c.location).or(Err(e)),
                    None => Err(e),
                }
            }
            r => r,
        }
    }

    /// `transformExpr`.
    pub fn transform_expr(&mut self, n: &Node) -> Result<Expr> {
        errors::check_stack_depth()?;
        match n {
            Node::AConst(c) => self.make_const(c),
            Node::ColumnRef(c) => self.transform_column_ref_hooked(c),
            Node::ParamRef(p)
                if let Some(h) = self.cx.params
                    && let Some(e) = h.param_ref(self.cx, p.number, p.location)? =>
            {
                Ok(e)
            }
            Node::ParamRef(p) => Err(self.pos(
                error!(
                    sqlstate::UNDEFINED_PARAMETER,
                    "there is no parameter $%d", p.number
                ),
                p.location,
            )),
            Node::AExpr(a) => self.transform_aexpr(a),
            Node::BoolExpr(b) => {
                let name = match b.boolop {
                    BoolExprType::And => "AND",
                    BoolExprType::Or => "OR",
                    BoolExprType::Not => "NOT",
                };
                let mut args = Vec::new();
                for a in &b.args {
                    let e = self.transform_expr(a)?;
                    args.push(self.cx.coerce_to_boolean(e, name)?);
                }
                Ok(Expr::Bool(BoolExpr {
                    boolop: b.boolop,
                    args,
                    location: Loc(b.location),
                }))
            }
            Node::TypeCast(tc) => self.transform_type_cast(tc),
            Node::FuncCall(fc) => {
                let before = self.srf_count;
                let mut args = Vec::new();
                for a in &fc.args {
                    args.push(match a {
                        Node::NamedArgExpr(na) => Expr::NamedArg(Box::new(NamedArgExpr {
                            arg: self.transform_expr(&na.arg)?,
                            name: na.name.clone(),
                            argnumber: -1,
                            location: Loc(na.location),
                        })),
                        a => self.transform_expr(a)?,
                    });
                }
                // transformFuncCall: WITHIN GROUP's ORDER BY expressions
                // count as arguments for the lookup.
                if fc.agg_within_group {
                    for sb in &fc.agg_order {
                        args.push(self.with_kind(super::ExprKind::OrderBy, |ps| {
                            ps.transform_expr(&sb.node)
                        })?);
                    }
                }
                let filter = self.transform_where_clause(fc.agg_filter.as_ref(), "FILTER")?;
                match self.cx.parse_func(fc, args)? {
                    Expr::Aggref(mut a) => {
                        a.aggfilter = filter;
                        self.transform_aggregate_call(*a, fc)
                    }
                    Expr::WindowFunc(mut w) => {
                        if self.srf_count != before {
                            return Err(self.pos(
                                error!(
                                    sqlstate::FEATURE_NOT_SUPPORTED,
                                    "window function calls cannot contain set-returning function calls"
                                )
                                .hint(
                                    "You might be able to move the set-returning function into a LATERAL FROM item.",
                                    vec![],
                                ),
                                self.last_srf,
                            ));
                        }
                        w.aggfilter = filter;
                        let over = fc.over.as_deref().expect("OVER");
                        self.transform_window_func_call(*w, over)
                    }
                    e @ Expr::Func(FuncExpr {
                        funcretset: true, ..
                    }) => {
                        self.check_srf_call_placement(before, fc.location)?;
                        self.srf_count += 1;
                        self.last_srf = e.location();
                        Ok(e)
                    }
                    e => Ok(e),
                }
            }
            Node::CaseExpr(c) => self.transform_case(c),
            Node::CoalesceExpr(c) => {
                let before = self.srf_count;
                let mut args = Vec::new();
                for a in &c.args {
                    args.push(self.transform_expr(a)?);
                }
                let refs: Vec<&Expr> = args.iter().collect();
                let t = self.cx.select_common_type(&refs, Some("COALESCE"))?;
                let args = args
                    .into_iter()
                    .map(|a| self.cx.coerce_to_common_type(a, t, "COALESCE"))
                    .collect::<Result<_>>()?;
                self.check_no_srf(before, "COALESCE")?;
                Ok(Expr::Coalesce(CoalesceExpr {
                    coalescetype: t,
                    coalescecollid: 0,
                    args,
                    location: Loc(c.location),
                    syn: Default::default(),
                }))
            }
            Node::NullTest(t) => {
                let arg = self.transform_expr(&t.arg)?;
                Ok(Expr::NullTest(NullTest {
                    argisrow: self.cx.type_is_rowtype(arg.typ()),
                    arg: Box::new(arg),
                    nulltesttype: t.nulltesttype,
                    location: Loc(t.location),
                }))
            }
            Node::BooleanTest(t) => {
                use ast::BoolTestType::*;
                let name = match t.booltesttype {
                    IsTrue => "IS TRUE",
                    IsNotTrue => "IS NOT TRUE",
                    IsFalse => "IS FALSE",
                    IsNotFalse => "IS NOT FALSE",
                    IsUnknown => "IS UNKNOWN",
                    IsNotUnknown => "IS NOT UNKNOWN",
                };
                let arg = self.transform_expr(&t.arg)?;
                let arg = self.cx.coerce_to_boolean(arg, name)?;
                Ok(Expr::BooleanTest(BooleanTest {
                    arg: Box::new(arg),
                    booltesttype: t.booltesttype,
                    location: Loc(t.location),
                }))
            }
            Node::CollateClause(c) => {
                // matches parse_expr.c transformCollateClause
                let arg = self.transform_expr(c.arg.as_ref().unwrap())?;
                let argtype = arg.typ();
                if argtype != UNKNOWN
                    && self.cx.cat.typ(argtype).is_none_or(|t| t.typcollation == 0)
                {
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "collations are not supported by type %s",
                            self.cx.format_type(argtype)
                        ),
                        c.location,
                    ));
                }
                let coll_oid =
                    crate::indexcmds::collation_oid(self.cx.cat, self.cx.sp, &c.collname)
                        .map_err(|e| self.pos(e, c.location))?;
                Ok(Expr::Collate(CollateExpr {
                    arg: Box::new(arg),
                    coll_oid,
                    location: Loc(c.location),
                }))
            }
            Node::SubLink(s) => self.transform_sub_link(s, None),
            Node::AArrayExpr(a) => self.transform_array_expr(a, 0, 0, -1),
            Node::RowExpr(r) => self.transform_row_expr(r),
            Node::MinMaxExpr(m) => {
                // transformMinMaxExpr
                let name = match m.op {
                    ast::MinMaxOp::IsGreatest => "GREATEST",
                    ast::MinMaxOp::IsLeast => "LEAST",
                };
                let mut args = Vec::new();
                for a in &m.args {
                    args.push(self.transform_expr(a)?);
                }
                let refs: Vec<&Expr> = args.iter().collect();
                let t = self.cx.select_common_type(&refs, Some(name))?;
                let args = args
                    .into_iter()
                    .map(|a| self.cx.coerce_to_common_type(a, t, name))
                    .collect::<Result<_>>()?;
                Ok(Expr::MinMax(MinMaxExpr {
                    minmaxtype: t,
                    minmaxcollid: 0,
                    inputcollid: 0,
                    op: m.op,
                    args,
                    location: Loc(m.location),
                }))
            }
            Node::SqlValueFunction(f) => {
                // transformSQLValueFunction
                use ast::SqlValueFunctionOp::*;
                let typ = match f.op {
                    CurrentDate => 1082,
                    CurrentTime | CurrentTimeN => 1266,
                    CurrentTimestamp | CurrentTimestampN => 1184,
                    Localtime | LocaltimeN => 1083,
                    Localtimestamp | LocaltimestampN => 1114,
                    _ => types::typoid::NAME,
                };
                use types::datetime::{
                    date::anytime_typmod_check, timestamp::anytimestamp_typmod_check,
                };
                let chk = match f.op {
                    CurrentTimeN => Some(anytime_typmod_check(true, f.typmod)),
                    LocaltimeN => Some(anytime_typmod_check(false, f.typmod)),
                    CurrentTimestampN => Some(anytimestamp_typmod_check(true, f.typmod)),
                    LocaltimestampN => Some(anytimestamp_typmod_check(false, f.typmod)),
                    _ => None,
                };
                let mut typmod = f.typmod;
                if let Some(r) = chk {
                    let (m, w) = r.map_err(|e| self.pos(e, f.location))?;
                    if let Some(w) = w {
                        self.cx.warn(w);
                    }
                    typmod = m;
                }
                Ok(Expr::SqlValueFunction(SqlValueFunction {
                    op: f.op,
                    typ,
                    typmod,
                    location: Loc(f.location),
                }))
            }
            Node::AIndirection(ind) => self.transform_indirection(ind),
            Node::GroupingFunc(g) => self.transform_grouping_func(g),
            Node::MergeSupportFunc(f) => {
                // transformMergeSupportFunc
                let mut p = Some(&*self);
                while let Some(ps) = p
                    && ps.expr_kind != super::ExprKind::MergeReturning
                {
                    p = ps.parent;
                }
                if p.is_none() {
                    return Err(self.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "MERGE_ACTION() can only be used in the RETURNING list of a MERGE command"
                        ),
                        f.location,
                    ));
                }
                Ok(Expr::MergeSupportFunc(crate::nodes::MergeSupportFunc {
                    msftype: types::typoid::TEXT,
                    msfcollid: 100, // DEFAULT_COLLATION_OID
                    location: Loc(f.location),
                }))
            }
            Node::JsonObjectConstructor(c) => self.transform_json_object_constructor(c),
            Node::JsonArrayConstructor(c) => self.transform_json_array_constructor(c),
            Node::JsonArrayQueryConstructor(c) => self.transform_json_array_query_constructor(c),
            Node::JsonObjectAgg(a) => self.transform_json_object_agg(a),
            Node::JsonArrayAgg(a) => self.transform_json_array_agg(a),
            Node::JsonParseExpr(j) => self.transform_json_parse_expr(j),
            Node::JsonScalarExpr(j) => self.transform_json_scalar_expr(j),
            Node::JsonSerializeExpr(j) => self.transform_json_serialize_expr(j),
            Node::JsonIsPredicate(p) => self.transform_json_is_predicate(p),
            Node::JsonFuncExpr(f) => self.transform_json_func_expr(f),
            Node::XmlExpr(x) => self.transform_xml_expr(x),
            Node::XmlSerialize(x) => self.transform_xml_serialize(x),
            Node::SetToDefault(d) => Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "DEFAULT is not allowed in this context"
                ),
                d.location,
            )),
            _ => Err(not_supported("this expression")),
        }
    }

    /// `make_const`.
    fn make_const(&self, c: &ast::AConst) -> Result<Expr> {
        let loc = Loc(c.location);
        let mk = |t: Oid, len: i16, v: Datum| {
            Ok(Expr::Const(Const {
                consttype: t,
                consttypmod: -1,
                constcollid: 0,
                constlen: len,
                value: Some(v),
                location: loc,
            }))
        };
        match &c.val {
            None => Ok(Expr::Const(Const {
                consttype: UNKNOWN,
                consttypmod: -1,
                constcollid: 0,
                constlen: -2,
                value: None,
                location: loc,
            })),
            Some(ast::Value::Integer(i)) => mk(INT4, 4, Datum::from_i32(*i)),
            Some(ast::Value::Float(f)) => match types::int8in(f) {
                Ok(v) if v as i32 as i64 == v => mk(INT4, 4, Datum::from_i32(v as i32)),
                Ok(v) => mk(INT8, 8, Datum::from_i64(v)),
                Err(_) => match types::numeric_in(f, -1) {
                    Ok(n) => mk(NUMERIC, -1, Datum::from_bytes(n)),
                    Err(e) => Err(self.pos(e, c.location)),
                },
            },
            Some(ast::Value::Boolean(b)) => mk(BOOL, 1, Datum::from_bool(*b)),
            Some(ast::Value::String(s)) => mk(UNKNOWN, -2, Datum::from_bytes(s.as_bytes())),
            // matches parse_node.c make_const T_BitString
            Some(ast::Value::BitString(s)) => match types::varbit::bit_in(s, -1) {
                Ok(v) => mk(types::typoid::BIT, -1, Datum::from_bytes(v)),
                Err(e) => Err(self.pos(e, c.location)),
            },
        }
    }

    /// matches src/backend/parser/parse_expr.c transformXmlExpr
    fn transform_xml_expr(&mut self, x: &ast::XmlExpr) -> Result<Expr> {
        use ast::XmlExprOp as O;
        let name = x.name.as_deref().map(|n| xml_name(n, false)).transpose()?;
        let mut args = Vec::new();
        let mut arg_names: Vec<String> = Vec::new();
        for r in &x.named_args {
            let val = r.val.as_ref().expect("XML named argument");
            let e = self.transform_expr(val)?;
            let argname = match (&r.name, val) {
                (Some(n), _) => xml_name(n, false)?,
                (None, Node::ColumnRef(_)) => xml_name(&super::target::figure_colname(val), true)?,
                _ => {
                    let e = if x.op == O::Element {
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "unnamed XML attribute value must be a column reference"
                        )
                    } else {
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "unnamed XML element value must be a column reference"
                        )
                    };
                    return Err(self.pos(e, r.location));
                }
            };
            if x.op == O::Element && arg_names.contains(&argname) {
                return Err(self.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "XML attribute name \"%s\" appears more than once", argname
                    ),
                    r.location,
                ));
            }
            args.push(e);
            arg_names.push(argname);
        }
        for (i, a) in x.args.iter().enumerate() {
            let e = self.transform_expr(a)?;
            let xml = types::typoid::XML;
            let target = match x.op {
                O::Concat => Some((xml, "XMLCONCAT")),
                O::Element | O::Serialize => None,
                O::Forest => Some((xml, "XMLFOREST")),
                O::Parse if i == 0 => Some((TEXT, "XMLPARSE")),
                O::Parse => {
                    args.push(self.cx.coerce_to_boolean(e, "XMLPARSE")?);
                    continue;
                }
                O::Pi => Some((TEXT, "XMLPI")),
                O::Root if i == 0 => Some((xml, "XMLROOT")),
                O::Root if i == 1 => Some((TEXT, "XMLROOT")),
                O::Root => Some((INT4, "XMLROOT")),
                O::Document => Some((xml, "IS DOCUMENT")),
            };
            args.push(match target {
                Some((t, what)) => self.cx.coerce_to_specific_type(e, t, what)?,
                None => e,
            });
        }
        Ok(Expr::XmlExpr(Box::new(crate::nodes::XmlExpr {
            op: x.op,
            name,
            arg_names,
            args,
            xmloption: x.xmloption,
            indent: x.indent,
            typ: types::typoid::XML,
            typmod: -1,
            location: Loc(x.location),
        })))
    }

    /// matches src/backend/parser/parse_expr.c transformXmlSerialize
    fn transform_xml_serialize(&mut self, xs: &ast::XmlSerialize) -> Result<Expr> {
        let a = self.transform_expr(&xs.expr)?;
        let a = self
            .cx
            .coerce_to_specific_type(a, types::typoid::XML, "XMLSERIALIZE")?;
        let (typ, typmod) = self.typename_type_id_and_mod(&xs.type_name)?;
        let x = Expr::XmlExpr(Box::new(crate::nodes::XmlExpr {
            op: ast::XmlExprOp::Serialize,
            name: None,
            arg_names: Vec::new(),
            args: vec![a],
            xmloption: xs.xmloption,
            indent: xs.indent,
            typ,
            typmod,
            location: Loc(xs.location),
        }));
        match self.cx.coerce_to_target_type(
            x,
            TEXT,
            typ,
            typmod,
            CoercionContext::Implicit,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(e) => Ok(e),
            None => Err(self.pos(
                error!(
                    sqlstate::CANNOT_COERCE,
                    "cannot cast XMLSERIALIZE result to %s",
                    self.cx.format_type(typ)
                ),
                xs.location,
            )),
        }
    }

    /// `typenameTypeIdAndMod` (parse_type.c).
    pub fn typename_type_id_and_mod(&self, tn: &ast::TypeName) -> Result<(Oid, i32)> {
        let pos = |e| self.pos(e, tn.location);
        if tn.setof {
            return Err(pos(not_supported("SETOF")));
        }
        let names: Vec<&str> = tn.names.iter().map(String::as_str).collect();
        let cat = self.cx.cat;
        // a shell type with modifiers: that error comes before "only a shell"
        if !tn.typmods.is_empty()
            && let Some(o) = cat
                .lookup_type_name(self.cx.sp, &names, !tn.array_bounds.is_empty(), false)
                .map_err(pos)?
            && cat.typ(o).is_some_and(|t| !t.typisdefined)
        {
            self.typename_type_mod(o, tn)?;
        }
        let t = cat
            .typename_type_id(self.cx.sp, &names, !tn.array_bounds.is_empty())
            .map_err(pos)?;
        self.typename_type_mod(t, tn).map(|m| (t, m))
    }

    /// `typenameTypeMod` (parse_type.c): the typmod `tn` gives type `t`.
    pub fn typename_type_mod(&self, t: Oid, tn: &ast::TypeName) -> Result<i32> {
        let pos = |e| self.pos(e, tn.location);
        if tn.typmods.is_empty() {
            return Ok(-1);
        }
        let ty = self.cx.cat.typ(t).unwrap();
        if !ty.typisdefined {
            return Err(pos(error!(
                sqlstate::SYNTAX_ERROR,
                "type modifier cannot be specified for shell type \"%s\"",
                tn.names.join(".")
            )));
        }
        if ty.typmodin == 0 {
            return Err(pos(error!(
                sqlstate::SYNTAX_ERROR,
                "type modifier is not allowed for type \"%s\"",
                tn.names.join(".")
            )));
        }
        let mut mods = Vec::new();
        for m in &tn.typmods {
            match m {
                Node::AConst(ast::AConst {
                    val: Some(ast::Value::Integer(i)),
                    ..
                }) => mods.push(*i),
                Node::AConst(_) | Node::ColumnRef(_) => {
                    return Err(pos(not_supported("this type modifier")));
                }
                _ => {
                    return Err(pos(error!(
                        sqlstate::SYNTAX_ERROR,
                        "type modifiers must be simple constants or identifiers"
                    )));
                }
            }
        }
        // The type's typmodin function, by its C name (a user type may borrow
        // another type's, e.g. numerictypmodin).
        let fname = self
            .cx
            .cat
            .proc(ty.typmodin)
            .map_or("", |p| p.prosrc.as_str());
        // timetypmodin, timestamptypmodin, intervaltypmodin .
        {
            use types::datetime::{date::anytime_typmod_check, timestamp as ts};
            let name = fname.strip_suffix("typmodin").unwrap_or("");
            let r = match name {
                "timestamp" | "timestamptz" => {
                    Some(ts::anytimestamp_typmodin(name == "timestamptz", &mods))
                }
                "time" | "timetz" => Some(if mods.len() != 1 {
                    Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid type modifier"
                    ))
                } else {
                    anytime_typmod_check(name == "timetz", mods[0])
                }),
                "interval" => Some(ts::intervaltypmodin(&mods).map(|m| (m, None))),
                _ => None,
            };
            if let Some(r) = r {
                let (m, w) = r.map_err(pos)?;
                if let Some(w) = w {
                    self.cx.warn(pos(w));
                }
                return Ok(m);
            }
        }
        if fname == "numerictypmodin" {
            return types::numerictypmodin(&mods).map_err(pos);
        }
        // bit, varbit: anybit_typmodin (varbit.c)
        if let Some(tname @ ("bit" | "varbit")) = fname.strip_suffix("typmodin") {
            if mods.len() != 1 {
                return Err(pos(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid type modifier"
                )));
            }
            if mods[0] < 1 {
                return Err(pos(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "length for type %s must be at least 1", tname
                )));
            }
            if mods[0] > MAX_ATTR_SIZE * 8 {
                return Err(pos(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "length for type %s cannot exceed %d",
                    tname,
                    MAX_ATTR_SIZE * 8
                )));
            }
            return Ok(mods[0]);
        }
        // ponytail: only the char/varchar typmodin (anychar_typmodin).
        let tname = match fname {
            "varchartypmodin" => "varchar",
            "bpchartypmodin" => "char",
            _ => return Err(pos(not_supported("type modifiers for this type"))),
        };
        if mods.len() != 1 {
            return Err(pos(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid type modifier"
            )));
        }
        if mods[0] < 1 {
            return Err(pos(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "length for type %s must be at least 1", tname
            )));
        }
        if mods[0] > MAX_ATTR_SIZE {
            return Err(pos(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "length for type %s cannot exceed %d", tname, MAX_ATTR_SIZE
            )));
        }
        Ok(mods[0] + 4)
    }

    /// `transformTypeCast`.
    fn transform_type_cast(&mut self, tc: &ast::TypeCast) -> Result<Expr> {
        let (target, typmod) = self.typename_type_id_and_mod(&tc.type_name)?;
        // An ARRAY[] cast to an array type gets the type passed down.
        let base = self.cx.cat.base_type(target);
        let elem = self.cx.cat.element_type(base);
        let expr = match &tc.arg {
            Node::AArrayExpr(a) if elem != 0 => self.transform_array_expr(a, base, elem, typmod)?,
            n => self.transform_expr(n)?,
        };
        let input = expr.typ();
        let location = if tc.location < 0 {
            tc.type_name.location
        } else {
            tc.location
        };
        let eloc = expr.location();
        match self.cx.coerce_to_target_type(
            expr,
            input,
            target,
            typmod,
            CoercionContext::Explicit,
            CoercionForm::ExplicitCast,
            location,
        )? {
            Some(e) => Ok(e),
            None => Err(self.pos(
                error!(
                    sqlstate::CANNOT_COERCE,
                    "cannot cast type %s to %s",
                    self.cx.format_type(input),
                    self.cx.format_type(target)
                ),
                if location >= 0 { location } else { eloc },
            )),
        }
    }

    fn op(&mut self, name: &[String], l: Option<&Node>, r: &Node, location: i32) -> Result<Expr> {
        let l = l.map(|l| self.transform_expr(l)).transpose()?;
        let r = self.transform_expr(r)?;
        let o = self.cx.make_op_any(name, l, r, location)?;
        if !o.opretset {
            return Ok(Expr::Op(o));
        }
        // ponytail: a set-returning operator is planned as a call of its
        // function (the SRF machinery only knows FuncExpr), so EXPLAIN shows
        // the function, not the operator.
        Ok(Expr::Func(FuncExpr {
            syn: Default::default(),
            funcid: o.opfuncid,
            funcresulttype: o.opresulttype,
            funcretset: true,
            funcvariadic: false,
            funcformat: CoercionForm::ExplicitCall,
            funccollid: o.opcollid,
            inputcollid: o.inputcollid,
            args: o.args,
            location: o.location,
        }))
    }

    fn transform_aexpr(&mut self, a: &ast::AExpr) -> Result<Expr> {
        let loc = a.location;
        let rexpr = || a.rexpr.as_ref().expect("A_Expr with no right operand");
        match a.kind {
            AExprKind::Op => {
                if a.rexpr.is_none() {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "postfix operators are not supported"
                    ));
                }
                // `row op (subquery)` is a ROWCOMPARE sublink.
                if let (Some(l @ Node::RowExpr(_)), Node::SubLink(sl)) = (&a.lexpr, rexpr())
                    && sl.sub_link_type == ast::SubLinkType::Expr
                {
                    return self.transform_sub_link(sl, Some((l, &a.name, loc)));
                }
                if let (Some(Node::RowExpr(l)), Node::RowExpr(r)) = (&a.lexpr, rexpr()) {
                    let l = self.row_args(l)?;
                    let r = self.row_args(r)?;
                    return self.make_row_comparison_op(&a.name, l, r, loc);
                }
                self.op(&a.name, a.lexpr.as_ref(), rexpr(), loc)
            }
            AExprKind::OpAny | AExprKind::OpAll => {
                let l = self.transform_expr(a.lexpr.as_ref().unwrap())?;
                let r = self.transform_expr(rexpr())?;
                self.cx
                    .make_scalar_array_op(&a.name, a.kind == AExprKind::OpAny, l, r, loc)
            }
            AExprKind::Distinct | AExprKind::NotDistinct => {
                let not = a.kind == AExprKind::NotDistinct;
                let is_null = |n: &Option<Node>| {
                    matches!(n, Some(Node::AConst(ast::AConst { val: None, .. })))
                };
                let nulltest = |ps: &mut Self, arg: &Node| -> Result<Expr> {
                    let e = ps.transform_expr(arg)?;
                    Ok(Expr::NullTest(NullTest {
                        argisrow: ps.cx.type_is_rowtype(e.typ()),
                        arg: Box::new(e),
                        nulltesttype: if not {
                            ast::NullTestType::IsNull
                        } else {
                            ast::NullTestType::IsNotNull
                        },
                        location: Loc(loc),
                    }))
                };
                if is_null(&a.rexpr) {
                    return nulltest(self, a.lexpr.as_ref().unwrap());
                }
                if is_null(&a.lexpr) {
                    return nulltest(self, rexpr());
                }
                if let (Some(Node::RowExpr(l)), Node::RowExpr(r)) = (&a.lexpr, rexpr()) {
                    // make_row_distinct_op
                    let (l, r) = (self.row_args(l)?, self.row_args(r)?);
                    if l.len() != r.len() {
                        return Err(self.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "unequal number of entries in row expressions"
                            ),
                            loc,
                        ));
                    }
                    let mut args = Vec::new();
                    for (l, r) in l.into_iter().zip(r) {
                        let mut o = self.cx.make_op(&a.name, Some(l), r, loc)?;
                        if o.opresulttype != BOOL {
                            return Err(self.pos(
                                error!(
                                    sqlstate::DATATYPE_MISMATCH,
                                    "%s requires = operator to yield boolean", "IS DISTINCT FROM"
                                ),
                                loc,
                            ));
                        }
                        o.kind = OpKind::Distinct;
                        args.push(Expr::Op(o));
                    }
                    let e = if args.len() == 1 {
                        args.pop().unwrap()
                    } else {
                        Expr::Bool(BoolExpr {
                            boolop: BoolExprType::Or,
                            args,
                            location: Loc(loc),
                        })
                    };
                    return Ok(if not {
                        Expr::Bool(BoolExpr {
                            boolop: BoolExprType::Not,
                            args: vec![e],
                            location: Loc(loc),
                        })
                    } else {
                        e
                    });
                }
                let mut o = match self.op(&a.name, a.lexpr.as_ref(), rexpr(), loc)? {
                    Expr::Op(o) => o,
                    _ => unreachable!(),
                };
                if o.opresulttype != BOOL {
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "%s requires = operator to yield boolean", "IS DISTINCT FROM"
                        ),
                        loc,
                    ));
                }
                o.kind = OpKind::Distinct;
                let e = Expr::Op(o);
                Ok(if not {
                    Expr::Bool(BoolExpr {
                        boolop: BoolExprType::Not,
                        args: vec![e],
                        location: Loc(loc),
                    })
                } else {
                    e
                })
            }
            AExprKind::Nullif => {
                let mut o = match self.op(&a.name, a.lexpr.as_ref(), rexpr(), loc)? {
                    Expr::Op(o) => o,
                    _ => unreachable!(),
                };
                if o.opresulttype != BOOL {
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "%s requires = operator to yield boolean", "NULLIF"
                        ),
                        loc,
                    ));
                }
                o.opresulttype = o.args[0].typ();
                o.kind = OpKind::NullIf;
                Ok(Expr::Op(o))
            }
            AExprKind::In => self.transform_aexpr_in(a),
            AExprKind::Like | AExprKind::Ilike | AExprKind::Similar => {
                self.op(&a.name, a.lexpr.as_ref(), rexpr(), loc)
            }
            AExprKind::Between
            | AExprKind::NotBetween
            | AExprKind::BetweenSym
            | AExprKind::NotBetweenSym => {
                let Node::List(l) = rexpr() else {
                    unreachable!()
                };
                let (av, bv, cv) = (a.lexpr.clone().unwrap(), l[0].clone(), l[1].clone());
                let op = |name: &str, x: &Node, y: &Node| {
                    Node::AExpr(Box::new(ast::AExpr {
                        kind: AExprKind::Op,
                        name: vec![name.to_string()],
                        lexpr: Some(x.clone()),
                        rexpr: Some(y.clone()),
                        rexpr_list_start: 0,
                        rexpr_list_end: 0,
                        location: loc,
                    }))
                };
                let b = |boolop, args| {
                    Node::BoolExpr(ast::BoolExpr {
                        boolop,
                        args,
                        location: loc,
                    })
                };
                use BoolExprType::{And, Or};
                let n = match a.kind {
                    AExprKind::Between => b(And, vec![op(">=", &av, &bv), op("<=", &av, &cv)]),
                    AExprKind::NotBetween => b(Or, vec![op("<", &av, &bv), op(">", &av, &cv)]),
                    AExprKind::BetweenSym => b(
                        Or,
                        vec![
                            b(And, vec![op(">=", &av, &bv), op("<=", &av, &cv)]),
                            b(And, vec![op(">=", &av, &cv), op("<=", &av, &bv)]),
                        ],
                    ),
                    _ => b(
                        And,
                        vec![
                            b(Or, vec![op("<", &av, &bv), op(">", &av, &cv)]),
                            b(Or, vec![op("<", &av, &cv), op(">", &av, &bv)]),
                        ],
                    ),
                };
                self.transform_expr(&n)
            }
        }
    }

    /// `transformAExprIn`.
    fn transform_aexpr_in(&mut self, a: &ast::AExpr) -> Result<Expr> {
        let use_or = a.name.first().map(String::as_str) != Some("<>");
        let lexpr = self.transform_expr(a.lexpr.as_ref().unwrap())?;
        let Some(Node::List(items)) = &a.rexpr else {
            unreachable!()
        };
        // (expression, written as ROW(...))
        let mut rvars = Vec::new();
        let mut rnonvars = Vec::new();
        let mut all = Vec::new();
        for i in items {
            let e = self.transform_expr(i)?;
            let row = matches!(i, Node::RowExpr(_));
            if super::clause::locate_var_of_level(&e, 0).is_none() {
                rnonvars.push(e.clone());
            } else {
                rvars.push((e.clone(), row));
            }
            all.push((e, row));
        }
        let mut result: Option<Expr> = None;
        let has_rvars = !rvars.is_empty();
        let mut rest = all;
        if rnonvars.len() > 1 {
            let mut allexprs: Vec<&Expr> = vec![&lexpr];
            allexprs.extend(rnonvars.iter());
            let mut scalar = self.cx.select_common_type(&allexprs, None)?;
            if scalar != 0 && !self.cx.verify_common_type(scalar, &allexprs) {
                scalar = 0;
            }
            let array = if scalar != 0 && scalar != catalog::pseudo::RECORD {
                self.cx.array_type(scalar)
            } else {
                0
            };
            if array != 0 {
                let elements = rnonvars
                    .into_iter()
                    .map(|e| self.cx.coerce_to_common_type(e, scalar, "IN"))
                    .collect::<Result<Vec<_>>>()?;
                let arr = Expr::Array(ArrayExpr {
                    array_typeid: array,
                    array_collid: 0,
                    element_typeid: scalar,
                    elements,
                    multidims: false,
                    location: Loc(-1),
                    // (with Vars in the list, no squashing in query jumbling)
                    list_start: Loc(if has_rvars { -1 } else { a.rexpr_list_start }),
                    list_end: Loc(if has_rvars { -1 } else { a.rexpr_list_end }),
                });
                result = Some(self.cx.make_scalar_array_op(
                    &a.name,
                    use_or,
                    lexpr.clone(),
                    arr,
                    a.location,
                )?);
                rest = rvars;
            }
        }
        let lrow = matches!(a.lexpr, Some(Node::RowExpr(_)));
        for (r, rrow) in rest {
            let cmp = match (&lexpr, r) {
                // ROW() op ROW() compares column by column
                (Expr::Row(l), Expr::Row(r)) if lrow && rrow => {
                    self.make_row_comparison_op(&a.name, l.args.clone(), r.args, a.location)?
                }
                (_, r) => Expr::Op(
                    self.cx
                        .make_op(&a.name, Some(lexpr.clone()), r, a.location)?,
                ),
            };
            let cmp = self.cx.coerce_to_boolean(cmp, "IN")?;
            result = Some(match result {
                None => cmp,
                Some(prev) => Expr::Bool(BoolExpr {
                    boolop: if use_or {
                        BoolExprType::Or
                    } else {
                        BoolExprType::And
                    },
                    args: vec![prev, cmp],
                    location: Loc(a.location),
                }),
            });
        }
        Ok(result.unwrap())
    }

    /// `transformArrayExpr`: `array_type` 0 = deduce from the elements.
    fn transform_array_expr(
        &mut self,
        a: &ast::AArrayExpr,
        mut array_type: Oid,
        mut element_type: Oid,
        typmod: i32,
    ) -> Result<Expr> {
        let mut multidims = false;
        let mut elems = Vec::with_capacity(a.elements.len());
        for e in &a.elements {
            let ne = if let Node::AArrayExpr(sub) = e {
                multidims = true;
                self.transform_array_expr(sub, array_type, element_type, typmod)?
            } else {
                let ne = self.transform_expr(e)?;
                let t = ne.typ();
                if t != INT2VECTOR && t != OIDVECTOR && self.cx.cat.element_type(t) != 0 {
                    multidims = true;
                }
                ne
            };
            elems.push(ne);
        }
        let (coerce_type, hard) = if array_type != 0 {
            (if multidims { array_type } else { element_type }, true)
        } else {
            if elems.is_empty() {
                return Err(self.pos(
                    error!(
                        sqlstate::INDETERMINATE_DATATYPE,
                        "cannot determine type of empty array"
                    )
                    .hint(
                        "Explicitly cast to the desired type, for example ARRAY[]::integer[].",
                        vec![],
                    ),
                    a.location,
                ));
            }
            let refs: Vec<&Expr> = elems.iter().collect();
            let t = self.cx.select_common_type(&refs, Some("ARRAY"))?;
            if multidims {
                array_type = t;
                element_type = self.cx.cat.element_type(t);
                if element_type == 0 {
                    return Err(self.pos(
                        error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "could not find element type for data type %s",
                            self.cx.format_type(t)
                        ),
                        a.location,
                    ));
                }
            } else {
                element_type = t;
                array_type = self.cx.array_type(t);
                if array_type == 0 {
                    return Err(self.pos(
                        error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "could not find array type for data type %s",
                            self.cx.format_type(t)
                        ),
                        a.location,
                    ));
                }
            }
            (t, false)
        };
        let mut out = Vec::with_capacity(elems.len());
        for e in elems {
            out.push(if hard {
                let t = e.typ();
                let loc = e.location();
                match self.cx.coerce_to_target_type(
                    e,
                    t,
                    coerce_type,
                    typmod,
                    CoercionContext::Explicit,
                    CoercionForm::ExplicitCast,
                    -1,
                )? {
                    Some(e) => e,
                    None => {
                        return Err(self.pos(
                            error!(
                                sqlstate::CANNOT_COERCE,
                                "cannot cast type %s to %s",
                                self.cx.format_type(t),
                                self.cx.format_type(coerce_type)
                            ),
                            loc,
                        ));
                    }
                }
            } else {
                self.cx.coerce_to_common_type(e, coerce_type, "ARRAY")?
            });
        }
        Ok(Expr::Array(ArrayExpr {
            array_typeid: array_type,
            array_collid: 0,
            element_typeid: element_type,
            elements: out,
            multidims,
            location: Loc(a.location),
            list_start: Loc(a.list_start),
            list_end: Loc(a.list_end),
        }))
    }

    /// `transformIndirection`: subscripts (field selection isn't here yet).
    fn transform_indirection(&mut self, ind: &ast::AIndirection) -> Result<Expr> {
        let mut result = self.transform_expr(&ind.arg)?;
        let location = result.location();
        let mut subs: Vec<&ast::AIndices> = Vec::new();
        for el in &ind.indirection {
            match el {
                ast::IndirectionEl::AIndices(a) => subs.push(a),
                ast::IndirectionEl::AStar => {
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "row expansion via \"*\" is not supported here"
                        ),
                        location,
                    ));
                }
                ast::IndirectionEl::String(name) => {
                    if !subs.is_empty() {
                        let (t, m) = (result.typ(), result.typmod());
                        result = Expr::SubscriptingRef(Box::new(
                            self.transform_container_subscripts(result, t, m, &subs, false)?,
                        ));
                        subs.clear();
                    }
                    result = self.field_select(result, name, location)?;
                }
            }
        }
        if !subs.is_empty() {
            let (t, m) = (result.typ(), result.typmod());
            result = Expr::SubscriptingRef(Box::new(
                self.transform_container_subscripts(result, t, m, &subs, false)?,
            ));
        }
        Ok(result)
    }

    /// The transformed arguments of a row constructor (`t.*` expanded).
    fn row_args(&mut self, r: &ast::RowExpr) -> Result<Vec<Expr>> {
        match self.transform_row_expr(r)? {
            Expr::Row(r) => Ok(r.args),
            _ => unreachable!(),
        }
    }

    /// `transformRowExpr`.
    fn transform_row_expr(&mut self, r: &ast::RowExpr) -> Result<Expr> {
        let mut args = Vec::new();
        for a in &r.args {
            match a {
                Node::ColumnRef(c) if matches!(c.fields.last(), Some(ast::ColumnField::AStar)) => {
                    args.extend(self.expand_column_ref_star(c)?.into_iter().map(|x| x.1));
                }
                a => args.push(self.transform_expr(a)?),
            }
        }
        let colnames = (1..=args.len()).map(|i| format!("f{i}")).collect();
        Ok(Expr::Row(RowExpr {
            args,
            row_typeid: catalog::pseudo::RECORD,
            row_format: r.row_format,
            colnames,
            wholerow: Default::default(),
            location: Loc(r.location),
        }))
    }

    /// `ParseComplexProjection` plus the errors of `ParseFuncOrColumn`:
    /// `(base).name`.
    pub(super) fn field_select(&self, base: Expr, name: &str, location: i32) -> Result<Expr> {
        self.field_select_ext(base, name, location, true)
    }

    /// [`field_select`](Self::field_select); `func_fallback`: an unknown
    /// field of a composite may be a function call name(x).
    pub(super) fn field_select_ext(
        &self,
        base: Expr,
        name: &str,
        location: i32,
        func_fallback: bool,
    ) -> Result<Expr> {
        let t = base.typ();
        let cat = self.cx.cat;
        let found: Option<(usize, Oid, i32, Oid)> = if t == catalog::pseudo::RECORD {
            self.record_columns(&base).and_then(|cols| {
                let i = cols.iter().position(|c| c.0 == name)?;
                Some((i, cols[i].1, cols[i].2, cols[i].3))
            })
        } else if self.cx.is_complex(t) {
            let relid = cat.typ(cat.base_type(t)).map_or(0, |t| t.typrelid);
            cat.columns(relid)
                .iter()
                .position(|a| a.attname == name && !a.attisdropped)
                .map(|i| {
                    let a = &cat.columns(relid)[i];
                    (i, a.atttypid, a.atttypmod, a.attcollation)
                })
        } else {
            // `(x).name` also reads as the function call name(x).
            let fc = ast::FuncCall {
                funcname: vec![name.to_string()],
                args: Vec::new(),
                agg_order: Vec::new(),
                agg_filter: None,
                over: None,
                ignore_nulls: 0,
                agg_within_group: false,
                agg_star: false,
                agg_distinct: false,
                func_variadic: false,
                funcformat: CoercionForm::ExplicitCall,
                location,
            };
            if let Ok(e) = self.cx.parse_func(&fc, vec![base.clone()])
                && !matches!(e, Expr::Aggref(_) | Expr::WindowFunc(_))
            {
                return Ok(e);
            }
            return Err(self.pos(
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "column notation .%s applied to type %s, which is not a composite type",
                    name,
                    self.cx.format_type(t)
                ),
                location,
            ));
        };
        let Some((i, resulttype, resulttypmod, resultcollid)) = found else {
            // `(x).name` also reads as the function call name(x).
            if func_fallback && t != catalog::pseudo::RECORD {
                let fc = ast::FuncCall {
                    funcname: vec![name.to_string()],
                    args: Vec::new(),
                    agg_order: Vec::new(),
                    agg_filter: None,
                    over: None,
                    ignore_nulls: 0,
                    agg_within_group: false,
                    agg_star: false,
                    agg_distinct: false,
                    func_variadic: false,
                    funcformat: CoercionForm::ExplicitCall,
                    location,
                };
                if let Ok(e) = self.cx.parse_func(&fc, vec![base.clone()])
                    && !matches!(e, Expr::Aggref(_) | Expr::WindowFunc(_))
                {
                    return Ok(e);
                }
            }
            return Err(self.pos(
                if t == catalog::pseudo::RECORD {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "could not identify column \"%s\" in record data type", name
                    )
                } else {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" not found in data type %s",
                        name,
                        self.cx.format_type(t)
                    )
                },
                location,
            ));
        };
        // (ROW(...)).f is just the argument.
        if let Some(r) = row_constructor(&base)
            && r.args.len() > i
            && (t == catalog::pseudo::RECORD
                || r.args.len()
                    == cat
                        .columns(cat.typ(cat.base_type(t)).map_or(0, |t| t.typrelid))
                        .len())
        {
            return Ok(r.args[i].clone());
        }
        Ok(Expr::FieldSelect(Box::new(FieldSelect {
            arg: base,
            fieldnum: i as i16 + 1,
            resulttype,
            resulttypmod,
            resultcollid,
        })))
    }

    /// `get_expr_result_tupdesc` / `expandRecordVariable` for a `record`
    /// expression: its columns as (name, type, typmod, collation), when
    /// known (a ROW(), a function with OUT parameters, a blessed record
    /// constant, a subquery's, WITH query's or join's column that is one
    /// of those).
    fn record_columns(&self, e: &Expr) -> Option<Vec<(String, Oid, i32, Oid)>> {
        record_columns_in(self.cx.cat, e, Scope::Ps(self))
    }

    /// `ExpandRowReference`: the fields of a composite-valued expression.
    pub(super) fn expand_row_reference(
        &self,
        base: Expr,
        location: i32,
    ) -> Result<Vec<(String, Expr)>> {
        let t = base.typ();
        let cat = self.cx.cat;
        if t == catalog::pseudo::RECORD {
            if let Expr::Row(r) = base {
                return Ok(r.colnames.into_iter().zip(r.args).collect());
            }
            let Some(cols) = self.record_columns(&base) else {
                return Err(self.pos(
                    not_supported("expanding a record that is not a row constructor"),
                    location,
                ));
            };
            return Ok((cols.into_iter().enumerate())
                .map(|(i, (name, resulttype, resulttypmod, resultcollid))| {
                    let fs = Expr::FieldSelect(Box::new(FieldSelect {
                        arg: base.clone(),
                        fieldnum: i as i16 + 1,
                        resulttype,
                        resulttypmod,
                        resultcollid,
                    }));
                    (name, fs)
                })
                .collect());
        }
        if !self.cx.is_complex(t) {
            return Err(self.pos(
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "type %s is not composite",
                    self.cx.format_type(t)
                ),
                location,
            ));
        }
        let relid = cat.typ(cat.base_type(t)).map_or(0, |t| t.typrelid);
        let cols = cat.columns(relid);
        let whole = row_constructor(&base).is_some_and(|r| r.args.len() == cols.len());
        let mut out = Vec::new();
        for (i, a) in cols.iter().enumerate() {
            if a.attisdropped {
                continue;
            }
            let e = match row_constructor(&base) {
                Some(r) if whole => r.args[i].clone(),
                _ => Expr::FieldSelect(Box::new(FieldSelect {
                    arg: base.clone(),
                    fieldnum: i as i16 + 1,
                    resulttype: a.atttypid,
                    resulttypmod: a.atttypmod,
                    resultcollid: a.attcollation,
                })),
            };
            out.push((a.attname.clone(), e));
        }
        Ok(out)
    }

    /// `jsonb_subscript_transform` (jsonbsubs.c): subscripts are integers or text.
    fn jsonb_subscript_transform(
        &mut self,
        base: Expr,
        container: Oid,
        ind: &[&ast::AIndices],
    ) -> Result<SubscriptingRef> {
        let mut upper = Vec::new();
        for a in ind {
            if a.is_slice || a.uidx.is_none() {
                let loc = a
                    .uidx
                    .as_ref()
                    .or(a.lidx.as_ref())
                    .map_or(-1, |n| n.location());
                return Err(self.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "jsonb subscript does not support slices"
                    ),
                    loc,
                ));
            }
            let e = self.transform_expr(a.uidx.as_ref().unwrap())?;
            let t = e.typ();
            let target = if t != UNKNOWN {
                let mut found = UNKNOWN;
                for tg in [INT4, TEXT] {
                    if self
                        .cx
                        .can_coerce_type(&[t], &[tg], CoercionContext::Implicit)
                    {
                        if found != UNKNOWN {
                            return Err(self.pos(
                                error!(
                                    sqlstate::DATATYPE_MISMATCH,
                                    "subscript type %s is not supported",
                                    self.cx.format_type(t)
                                )
                                .hint(
                                    "jsonb subscript must be coercible to only one type, integer or text.",
                                    vec![],
                                ),
                                e.location(),
                            ));
                        }
                        found = tg;
                    }
                }
                if found == UNKNOWN {
                    return Err(self.pos(
                        error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "subscript type %s is not supported",
                            self.cx.format_type(t)
                        )
                        .hint(
                            "jsonb subscript must be coercible to either integer or text.",
                            vec![],
                        ),
                        e.location(),
                    ));
                }
                found
            } else {
                TEXT
            };
            let loc = e.location();
            let e = self.cx.coerce_type(
                e,
                t,
                target,
                -1,
                CoercionContext::Implicit,
                CoercionForm::ImplicitCast,
                -1,
            )?;
            let _ = loc;
            upper.push(Some(e));
        }
        Ok(SubscriptingRef {
            refcontainertype: container,
            refelemtype: types::typoid::JSONB,
            refrestype: types::typoid::JSONB,
            reftypmod: -1,
            refcollid: 0,
            refupperindexpr: upper,
            reflowerindexpr: Vec::new(),
            refexpr: base,
            refassgnexpr: None,
        })
    }

    /// An extension's subscripting handler ([`ext::Subscripting`]), as
    /// hstore_subs.c's `hstore_subscript_transform`.
    fn ext_subscript_transform(
        &mut self,
        h: &dyn ext::Subscripting,
        base: Expr,
        container: Oid,
        ind: &[&ast::AIndices],
    ) -> Result<SubscriptingRef> {
        let slice = ind.iter().any(|a| a.is_slice);
        let (subtype, elemtype) = ext::host::host_result(
            h.types(ind.len(), slice || ind.iter().any(|a| a.uidx.is_none())),
        )?;
        let mut upper = Vec::new();
        for a in ind {
            let n = a.uidx.as_ref().unwrap();
            let e = self.transform_expr(n)?;
            let t = e.typ();
            let sub = match self.cx.coerce_to_target_type(
                e,
                t,
                subtype,
                -1,
                CoercionContext::Assignment,
                CoercionForm::ImplicitCast,
                -1,
            )? {
                Some(e) => e,
                None => {
                    let e = ext::host::host_error(h.bad_subscript_type());
                    return Err(self.pos(e, n.location()));
                }
            };
            upper.push(Some(sub));
        }
        Ok(SubscriptingRef {
            refcontainertype: container,
            refelemtype: elemtype,
            refrestype: elemtype,
            reftypmod: -1,
            refcollid: 0,
            refupperindexpr: upper,
            reflowerindexpr: Vec::new(),
            refexpr: base,
            refassgnexpr: None,
        })
    }

    /// `transformContainerSubscripts` with `array_subscript_transform`.
    pub(crate) fn transform_container_subscripts(
        &mut self,
        base: Expr,
        mut container: Oid,
        mut typmod: i32,
        ind: &[&ast::AIndices],
        assignment: bool,
    ) -> Result<SubscriptingRef> {
        if !assignment {
            // transformContainerType
            let (b, m) = self.cx.cat.base_type_and_typmod(container, typmod);
            typmod = m;
            container = match b {
                INT2VECTOR => INT2ARRAY,
                OIDVECTOR => OIDARRAY,
                t => t,
            };
        }
        if self
            .cx
            .cat
            .typ(container)
            .is_some_and(|t| t.typsubscript == crate::exec::expr::JSONB_SUBSCRIPT_HANDLER)
        {
            return self.jsonb_subscript_transform(base, container, ind);
        }
        if let Some(h) = crate::exec::expr::ext_subscripting(self.cx.cat, container) {
            return self.ext_subscript_transform(h.as_ref(), base, container, ind);
        }
        let mut elem = self.cx.cat.element_type(container);
        // raw_array_subscript_handler: fixed-length "arrays" (point, box, ...)
        if elem == 0 {
            elem = match self.cx.cat.typ(container) {
                Some(t) if t.typsubscript == crate::exec::expr::RAW_ARRAY_SUBSCRIPT_HANDLER => {
                    t.typelem
                }
                _ => 0,
            };
        }
        if elem == 0 {
            return Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "cannot subscript type %s because it does not support subscripting",
                    self.cx.format_type(container)
                ),
                base.location(),
            ));
        }
        let slice = ind.iter().any(|a| a.is_slice);
        let sub = |ps: &mut Self, n: &Node| -> Result<Expr> {
            let e = ps.transform_expr(n)?;
            let t = e.typ();
            match ps.cx.coerce_to_target_type(
                e,
                t,
                INT4,
                -1,
                CoercionContext::Assignment,
                CoercionForm::ImplicitCast,
                -1,
            )? {
                Some(e) => Ok(e),
                None => Err(ps.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "array subscript must have type integer"
                    ),
                    n.location(),
                )),
            }
        };
        let (mut upper, mut lower) = (Vec::new(), Vec::new());
        for a in ind {
            if slice {
                lower.push(match &a.lidx {
                    Some(n) => Some(sub(self, n)?),
                    None if !a.is_slice => Some(Expr::Const(Const {
                        consttype: INT4,
                        consttypmod: -1,
                        constcollid: 0,
                        constlen: 4,
                        value: Some(Datum::from_i32(1)),
                        location: Loc(-1),
                    })),
                    None => None,
                });
            }
            upper.push(match &a.uidx {
                Some(n) => Some(sub(self, n)?),
                None => None,
            });
        }
        if upper.len() > types::array::MAXDIM {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "number of array dimensions (%d) exceeds the maximum allowed (%d)",
                upper.len() as i32,
                types::array::MAXDIM as i32
            ));
        }
        Ok(SubscriptingRef {
            refcontainertype: container,
            refelemtype: elem,
            refrestype: if slice { container } else { elem },
            reftypmod: typmod,
            refcollid: 0,
            refupperindexpr: upper,
            reflowerindexpr: lower,
            refexpr: base,
            refassgnexpr: None,
        })
    }

    /// `transformCaseExpr`.
    fn transform_case(&mut self, c: &ast::CaseExpr) -> Result<Expr> {
        let before = self.srf_count;
        let mut arg = match &c.arg {
            Some(a) => Some(self.transform_expr(a)?),
            None => None,
        };
        if let Some(a) = &arg
            && a.typ() == UNKNOWN
        {
            arg = Some(
                self.cx
                    .coerce_to_common_type(arg.take().unwrap(), TEXT, "CASE")?,
            );
        }
        // Collations of the test expression first, for the placeholder.
        if let Some(a) = &mut arg {
            super::collate::assign_expr_collations(self.cx.cat, a);
        }
        let placeholder = arg.as_ref().map(|a| {
            Expr::CaseTest(CaseTestExpr {
                type_id: a.typ(),
                type_mod: a.typmod(),
                collation: a.collation(),
            })
        });
        let mut whens = Vec::new();
        for w in &c.args {
            let cond = match &placeholder {
                Some(p) => {
                    let r = self.transform_expr(&w.expr)?;
                    Expr::Op(
                        self.cx
                            .make_op(&["=".into()], Some(p.clone()), r, w.location)?,
                    )
                }
                None => self.transform_expr(&w.expr)?,
            };
            let cond = self.cx.coerce_to_boolean(cond, "CASE/WHEN")?;
            let result = self.transform_expr(&w.result)?;
            whens.push(CaseWhen {
                expr: cond,
                result,
                location: Loc(w.location),
            });
        }
        let defresult = match &c.defresult {
            Some(d) => self.transform_expr(d)?,
            None => super::null_const(UNKNOWN),
        };
        let mut results: Vec<&Expr> = vec![&defresult];
        results.extend(whens.iter().map(|w| &w.result));
        let t = self.cx.select_common_type(&results, Some("CASE"))?;
        let defresult = self.cx.coerce_to_common_type(defresult, t, "CASE/ELSE")?;
        for w in &mut whens {
            let r = std::mem::replace(&mut w.result, super::null_const(UNKNOWN));
            w.result = self.cx.coerce_to_common_type(r, t, "CASE/WHEN")?;
        }
        self.check_no_srf(before, "CASE")?;
        Ok(Expr::Case(CaseExpr {
            casetype: t,
            casecollid: 0,
            arg: arg.map(Box::new),
            args: whens,
            defresult: Box::new(defresult),
            location: Loc(c.location),
        }))
    }
}

/// `typenameTypeIdAndMod` for a type name parsed from `sql` (positions
/// are within it).
pub fn type_name_type_id_and_mod(
    cat: &catalog::CatalogSnapshot,
    sp: &catalog::SearchPath,
    sql: &str,
    tn: &ast::TypeName,
) -> Result<(Oid, i32)> {
    let cx = super::Cx {
        cat,
        sp,
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    ParseState::new(&cx).typename_type_id_and_mod(tn)
}

/// `parseTypeString` (parse_type.c): the type and typmod named by a
/// string, e.g. `pg_input_is_valid`'s second argument. Errors have no
/// position.
// ponytail: parsed as `SELECT CAST(NULL AS <s>)` (the parser has no
// type-name mode); syntax errors lack stock's `invalid type name` context
// line and one at the end of `s` points at the `)`.
pub(crate) fn parse_type_string(
    cat: &catalog::CatalogSnapshot,
    sp: &catalog::SearchPath,
    s: &str,
) -> Result<(Oid, i32)> {
    let invalid = || error!(sqlstate::SYNTAX_ERROR, "invalid type name \"%s\"", s);
    const PREFIX: &str = "SELECT CAST(NULL AS ";
    // Positions count within `s`.
    let unpos = |mut e: errors::PgError| {
        e.position = e
            .position
            .and_then(|p| p.checked_sub(PREFIX.len() as u32))
            .filter(|&p| p > 0 && p as usize <= s.chars().count());
        e
    };
    if s.trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
        .is_empty()
    {
        return Err(invalid());
    }
    let sql = format!("{PREFIX}{s})");
    let stmts = parser::raw_parser(&sql, Default::default(), &mut Vec::new()).map_err(|e| {
        // pts_error_callback
        let mut e = unpos(e);
        e.context = Some(errors::Msg {
            id: "invalid type name \"%s\"",
            args: vec![s.into()],
        });
        e
    })?;
    let tn = match stmts.as_slice() {
        [st] => match &st.stmt {
            ast::Stmt::Select(sel)
                if sel.target_list.len() == 1
                    && sel.from_clause.is_empty()
                    && sel.where_clause.is_none()
                    && sel.sort_clause.is_empty()
                    && sel.limit_count.is_none()
                    && sel.limit_offset.is_none()
                    && sel.op == ast::SetOperation::None
                    && sel.locking_clause.is_empty()
                    && sel.into_clause.is_none()
                    && sel.target_list[0].name.is_none() =>
            {
                match &sel.target_list[0].val {
                    Some(Node::TypeCast(tc))
                        if tc.location >= 0
                            && matches!(&tc.arg, Node::AConst(c) if c.val.is_none()) =>
                    {
                        Some(&tc.type_name)
                    }
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    };
    let tn = tn.filter(|t| !t.setof).ok_or_else(invalid)?;
    let cx = super::Cx {
        cat,
        sp,
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        sql: s,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let ps = ParseState::new(&cx);
    // (stock has no pstate here, so no positions)
    let (t, typmod) = ps.typename_type_id_and_mod(tn).map_err(|mut e| {
        e.position = None;
        e
    })?;
    if !cat.typ(t).is_some_and(|t| t.typisdefined) {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "type \"%s\" is only a shell", s
        ));
    }
    Ok((t, typmod))
}

/// A row constructor, or an OLD/NEW whole-row reference (one in a
/// `ReturningExpr`, whose columns read as NULL when its row is absent).
fn row_constructor(e: &Expr) -> Option<&RowExpr> {
    match e {
        Expr::Row(r) => Some(r),
        Expr::Returning(x) => match &x.retexpr {
            Expr::Row(r) => Some(r),
            _ => None,
        },
        _ => None,
    }
}

/// A query level for [`record_columns_in`]: one being analyzed, or an
/// analyzed subquery / WITH query below level `.1`.
#[derive(Clone, Copy)]
enum Scope<'s, 'a> {
    Ps(&'s ParseState<'a>),
    Q(&'s Query, &'s Scope<'s, 'a>),
}

impl<'s, 'a> Scope<'s, 'a> {
    fn up(self, n: u32) -> Option<Scope<'s, 'a>> {
        match self {
            Scope::Ps(p) => {
                let mut p = p;
                for _ in 0..n {
                    p = p.parent?;
                }
                Some(Scope::Ps(p))
            }
            Scope::Q(_, parent) if n > 0 => parent.up(n - 1),
            s => Some(s),
        }
    }

    fn rte(self, varno: usize) -> Option<&'s RangeTblEntry> {
        let rt = match self {
            Scope::Ps(p) => &p.rtable,
            Scope::Q(q, _) => &q.rtable,
        };
        rt.get(varno.wrapping_sub(1))
    }

    fn cte_query(self, name: &str) -> Option<Query> {
        match self {
            Scope::Ps(p) => p
                .ctes
                .iter()
                .find(|c| c.name == name)?
                .query
                .borrow()
                .clone(),
            Scope::Q(q, _) => Some(q.cte_list.iter().find(|c| c.ctename == name)?.query.clone()),
        }
    }
}

/// [`ParseState::record_columns`] in query level `sc` (parse_target.c
/// `expandRecordVariable`, funcapi.c `get_expr_result_tupdesc`).
fn record_columns_in(
    cat: &catalog::CatalogSnapshot,
    e: &Expr,
    sc: Scope<'_, '_>,
) -> Option<Vec<(String, Oid, i32, Oid)>> {
    match e {
        Expr::Row(r) => Some(
            (r.colnames.iter().zip(&r.args))
                .map(|(n, a)| (n.clone(), a.typ(), a.typmod(), a.collation()))
                .collect(),
        ),
        // build_function_result_tupdesc_t
        Expr::Func(f) => {
            let p = cat.proc(f.funcid)?;
            let (modes, types) = (p.proargmodes.as_ref()?, p.proallargtypes.as_ref()?);
            let outs = (0..modes.len()).filter(|&i| matches!(modes[i], b'o' | b'b' | b't'));
            // resolve_polymorphic_tupdesc: from the actual arguments
            let mut types = types.clone();
            if outs
                .clone()
                .any(|i| super::coerce::is_polymorphic(types[i]))
            {
                let actual: Vec<Oid> = crate::exec::expr::expand_function_arguments(cat, f)
                    .ok()?
                    .iter()
                    .map(Expr::typ)
                    .collect();
                let idx: Vec<usize> = outs.clone().collect();
                let cols = idx.iter().map(|&i| types[i]).collect();
                let cols =
                    crate::exec::expr::resolve_polymorphic(cat, &actual, &p.proargtypes, cols)
                        .ok()?;
                for (&i, t) in idx.iter().zip(cols) {
                    types[i] = t;
                }
            }
            Some(
                outs.enumerate()
                    .map(|(k, i)| {
                        let name = (p.proargnames.as_ref().and_then(|n| n.get(i)))
                            .filter(|n| !n.is_empty())
                            .cloned()
                            .unwrap_or_else(|| format!("column{}", k + 1));
                        let t = types[i];
                        (name, t, -1, cat.typ(t).map_or(0, |t| t.typcollation))
                    })
                    .collect(),
            )
        }
        // a blessed record constant: its typmod names the columns
        Expr::Const(k) if k.consttype == catalog::pseudo::RECORD => {
            let (_, typmod) = catalog::record::type_and_typmod(k.value.as_ref()?)?;
            let d = catalog::record::lookup_record(&cat.rows.record_types, typmod).ok()?;
            Some(
                d.attrs
                    .into_iter()
                    .map(|a| {
                        let coll = cat.typ(a.typid).map_or(0, |t| t.typcollation);
                        (a.name, a.typid, -1, coll)
                    })
                    .collect(),
            )
        }
        Expr::Var(v) if v.varattno > 0 => {
            let lvl = sc.up(v.varlevelsup)?;
            let attno = v.varattno as usize;
            match &lvl.rte(v.varno)?.kind {
                RteKind::Subquery(q) => {
                    let t = q.target_list.get(attno - 1)?;
                    record_columns_in(cat, &t.expr, Scope::Q(q, &lvl))
                }
                RteKind::Join { aliasvars, .. } => {
                    record_columns_in(cat, aliasvars.get(attno - 1)?, lvl)
                }
                RteKind::Cte {
                    ctename, levelsup, ..
                } => {
                    let owner = lvl.up(*levelsup)?;
                    let q = owner.cte_query(ctename)?;
                    let t = q.target_list.get(attno - 1)?;
                    record_columns_in(cat, &t.expr, Scope::Q(&q, &owner))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// `map_sql_identifier_to_xml_name(ident, fully_escaped, false)`, which
/// without libxml is NO_XML_SUPPORT.
fn xml_name(ident: &str, fully_escaped: bool) -> Result<String> {
    #[cfg(feature = "xml")]
    return Ok(xml::map_sql_identifier_to_xml_name(
        ident,
        fully_escaped,
        false,
    ));
    #[cfg(not(feature = "xml"))]
    {
        let _ = (ident, fully_escaped);
        Err(crate::exec::typeio::no_xml_support())
    }
}
