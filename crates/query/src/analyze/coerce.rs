//! Type coercion: src/backend/parser/parse_coerce.c.

use super::{Cx, TYPCATEGORY_STRING, string_type_datum};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::*;
use catalog::pseudo::*;
use errors::{Result, error, sqlstate};
use parser::ast::CoercionForm;
use storage::Oid;
use types::typoid::{BOOL, INT4, TEXT};

pub(crate) const INTERNAL: Oid = 2281;
const OIDVECTOR: Oid = 30;
const INT2VECTOR: Oid = 22;
const TEXTARRAY: Oid = 1009;
const INTERVAL: Oid = 1186;

/// `CoercionContext`, in increasing permissiveness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoercionContext {
    Implicit,
    Assignment,
    Plpgsql,
    Explicit,
}

/// `CoercionPathType` (with the function where there is one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Path {
    None,
    Func(Oid),
    Relabel,
    ArrayCoerce,
    ViaIO,
}

/// `IsPolymorphicType`.
pub(crate) fn is_polymorphic(t: Oid) -> bool {
    matches!(
        t,
        ANYELEMENT
            | ANYARRAY
            | ANYNONARRAY
            | ANYENUM
            | ANYRANGE
            | ANYMULTIRANGE
            | ANYCOMPATIBLE
            | ANYCOMPATIBLEARRAY
            | ANYCOMPATIBLENONARRAY
            | ANYCOMPATIBLERANGE
            | ANYCOMPATIBLEMULTIRANGE
    )
}

fn is_family1(t: Oid) -> bool {
    matches!(
        t,
        ANYELEMENT | ANYARRAY | ANYNONARRAY | ANYENUM | ANYRANGE | ANYMULTIRANGE
    )
}

fn mismatch(msg: errors::PgError) -> Result<Oid> {
    Err(msg)
}

impl Cx<'_> {
    /// `TypeCategory`.
    pub fn type_category(&self, t: Oid) -> u8 {
        self.category(t).0
    }

    /// `IsPreferredType`.
    pub fn is_preferred(&self, category: u8, t: Oid) -> bool {
        let (c, p) = self.category(t);
        (category == c || category == 0) && p
    }

    /// `find_coercion_pathway`.
    pub(crate) fn find_coercion_pathway(
        &self,
        target: Oid,
        source: Oid,
        cc: CoercionContext,
    ) -> Path {
        let source = if source != 0 {
            self.cat.base_type(source)
        } else {
            source
        };
        let target = if target != 0 {
            self.cat.base_type(target)
        } else {
            target
        };
        if source == target {
            return Path::Relabel;
        }
        if source == INTERNAL || target == INTERNAL {
            return Path::None;
        }
        let mut result = Path::None;
        if let Some(c) = self.cat.cast(source, target) {
            let castcontext = match c.castcontext {
                b'i' => CoercionContext::Implicit,
                b'a' => CoercionContext::Assignment,
                _ => CoercionContext::Explicit,
            };
            if cc >= castcontext {
                result = match c.castmethod {
                    b'f' => Path::Func(c.castfunc),
                    b'i' => Path::ViaIO,
                    _ => Path::Relabel,
                };
            }
        } else {
            if target != OIDVECTOR && target != INT2VECTOR {
                let te = self.cat.element_type(target);
                let se = self.cat.element_type(source);
                if te != 0 && se != 0 && self.find_coercion_pathway(te, se, cc) != Path::None {
                    result = Path::ArrayCoerce;
                }
            }
            // Automatic I/O conversion to and from string types.
            if result == Path::None
                && ((cc >= CoercionContext::Assignment
                    && self.type_category(target) == TYPCATEGORY_STRING)
                    || (cc >= CoercionContext::Explicit
                        && self.type_category(source) == TYPCATEGORY_STRING))
            {
                result = Path::ViaIO;
            }
        }
        if result == Path::None && cc == CoercionContext::Plpgsql {
            result = Path::ViaIO;
        }
        result
    }

    /// `find_typmod_coercion_function`: the length coercion of a type.
    fn find_typmod_coercion_function(&self, t: Oid) -> Path {
        let elem = self.cat.element_type(t);
        let key = if elem != 0 { elem } else { t };
        match self.cat.cast(key, key) {
            Some(c) if c.castfunc != 0 && elem != 0 => Path::ArrayCoerce,
            Some(c) if c.castfunc != 0 => Path::Func(c.castfunc),
            _ => Path::None,
        }
    }

    /// `typeInheritsFrom` (pg_inherits.c): `sub` (or a domain over it) is
    /// the row type of a table inheriting from row type `sup`'s table.
    fn type_inherits_from(&self, sub: Oid, sup: Oid) -> bool {
        let c = self
            .cat
            .typ(self.cat.base_type(sub))
            .map_or(0, |t| t.typrelid);
        let p = self.cat.typ(sup).map_or(0, |t| t.typrelid);
        c != 0 && p != 0 && c != p && self.cat.find_all_inheritors(p).contains(&c)
    }

    /// `is_complex_array`: an array of a composite type.
    fn is_complex_array(&self, t: Oid) -> bool {
        let e = self.cat.element_type(t);
        e != 0 && self.is_complex(e)
    }

    /// `typeIsOfTypedTable`: `reltype` is the row type of a typed table of
    /// type `reloftype` (or a domain over it).
    fn type_is_of_typed_table(&self, reltype: Oid, reloftype: Oid) -> bool {
        let relid = self
            .cat
            .typ(self.cat.base_type(reltype))
            .map_or(0, |t| t.typrelid);
        relid != 0
            && self
                .cat
                .rel(relid)
                .is_some_and(|r| r.reloftype == reloftype)
    }

    /// `can_coerce_type`.
    pub fn can_coerce_type(&self, inputs: &[Oid], targets: &[Oid], cc: CoercionContext) -> bool {
        let mut have_generics = false;
        for (&input, &target) in inputs.iter().zip(targets) {
            if input == target {
                continue;
            }
            if input == INTERNAL || target == INTERNAL {
                return false;
            }
            if target == ANY {
                continue;
            }
            if is_polymorphic(target) {
                have_generics = true;
                continue;
            }
            if input == UNKNOWN {
                continue;
            }
            if self.find_coercion_pathway(target, input, cc) != Path::None {
                continue;
            }
            if input == RECORD && self.is_complex(target) {
                continue;
            }
            if target == RECORD && self.is_complex(input) {
                continue;
            }
            if target == RECORDARRAY && self.is_complex_array(input) {
                continue;
            }
            if self.type_inherits_from(input, target) || self.type_is_of_typed_table(input, target)
            {
                continue;
            }
            return false;
        }
        !have_generics || self.check_generic_type_consistency(inputs, targets)
    }

    /// `coerce_type`. Errors from input functions point at the literal.
    #[allow(clippy::too_many_arguments)]
    pub fn coerce_type(
        &self,
        node: Expr,
        input: Oid,
        target: Oid,
        typmod: i32,
        cc: CoercionContext,
        cformat: CoercionForm,
        location: i32,
    ) -> Result<Expr> {
        if target == input {
            return Ok(node);
        }
        if matches!(
            target,
            ANY | ANYELEMENT | ANYNONARRAY | ANYCOMPATIBLE | ANYCOMPATIBLENONARRAY
        ) {
            return Ok(node);
        }
        if matches!(
            target,
            ANYARRAY
                | ANYENUM
                | ANYRANGE
                | ANYMULTIRANGE
                | ANYCOMPATIBLEARRAY
                | ANYCOMPATIBLERANGE
                | ANYCOMPATIBLEMULTIRANGE
        ) && input != UNKNOWN
        {
            let base = self.cat.base_type(input);
            if base != input {
                return Ok(relabel(node, base, -1, cformat, location));
            }
            return Ok(node);
        }
        if input == UNKNOWN
            && let Expr::Param(p) = &node
            && let Some(h) = self.params
            && let Some(e) = h.coerce_param(self, p, target, typmod, location)?
        {
            // the hook gave the Param its type; coerce from there
            let t = e.typ();
            return self.coerce_type(e, t, target, typmod, cc, cformat, location);
        }
        if input == UNKNOWN
            && let Expr::Const(con) = &node
        {
            let (base, basemod) = self.cat.base_type_and_typmod(target, typmod);
            let input_typmod = if base == INTERVAL { basemod } else { -1 };
            let value = match &con.value {
                None => None,
                Some(d) => {
                    let s = String::from_utf8_lossy(d.as_bytes());
                    let v = string_type_datum(self, base, &s, input_typmod)
                        .map_err(|e| self.pos(e, con.location.0))?;
                    // WARNINGs of the input function (xml_in) point at the literal too
                    let w: Vec<_> = self.dt.warnings.lock().unwrap().drain(..).collect();
                    for w in w {
                        self.warn(self.pos(w, con.location.0));
                    }
                    Some(v)
                }
            };
            let newcon = Expr::Const(Const {
                consttype: base,
                consttypmod: input_typmod,
                constcollid: self.cat.typ(base).map_or(0, |t| t.typcollation),
                constlen: self.typlen(base),
                value,
                location: con.location,
            });
            return Ok(
                self.coerce_to_domain(newcon, base, basemod, target, cc, cformat, location, false)
            );
        }
        if let Expr::Collate(coll) = node {
            // Push the coercion under the COLLATE; drop it if the target
            // isn't collatable.
            let r = self.coerce_type(*coll.arg, input, target, typmod, cc, cformat, location)?;
            return Ok(
                if self.cat.typ(target).is_some_and(|t| t.typcollation != 0) {
                    Expr::Collate(CollateExpr {
                        arg: Box::new(r),
                        ..coll
                    })
                } else {
                    r
                },
            );
        }
        match self.find_coercion_pathway(target, input, cc) {
            Path::None => {}
            Path::Relabel => {
                let (base, basemod) = self.cat.base_type_and_typmod(target, typmod);
                let result = self.coerce_to_domain(
                    node.clone(),
                    base,
                    basemod,
                    target,
                    cc,
                    cformat,
                    location,
                    false,
                );
                return Ok(if result == node {
                    relabel(result, target, -1, cformat, location)
                } else {
                    result
                });
            }
            path => {
                let (base, basemod) = self.cat.base_type_and_typmod(target, typmod);
                let result = self
                    .build_coercion_expression(node, path, base, basemod, cc, cformat, location)?;
                return Ok(self
                    .coerce_to_domain(result, base, basemod, target, cc, cformat, location, true));
            }
        }
        if input == RECORD && self.is_complex(target) {
            return self.coerce_record_to_complex(node, target, cc, cformat, location);
        }
        if target == RECORD && self.is_complex(input) {
            return Ok(node);
        }
        if target == RECORDARRAY && self.is_complex_array(input) {
            // no RelabelType here
            return Ok(node);
        }
        if self.type_inherits_from(input, target) || self.type_is_of_typed_table(input, target) {
            // a run-time conversion by column name; a domain input is
            // relabeled to its base type first
            let base = self.cat.base_type(input);
            let arg = if base != input {
                relabel(node, base, -1, CoercionForm::ImplicitCast, location)
            } else {
                node
            };
            return Ok(Expr::ConvertRowtype(Box::new(ConvertRowtypeExpr {
                arg,
                resulttype: target,
                convertformat: cformat,
                location: Loc(location),
            })));
        }
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "failed to find conversion function from %s to %s",
            self.format_type(input),
            self.format_type(target)
        ))
    }

    /// `coerce_record_to_complex`: a `ROW(...)` cast to a named composite.
    fn coerce_record_to_complex(
        &self,
        node: Expr,
        target: Oid,
        cc: CoercionContext,
        cformat: CoercionForm,
        location: i32,
    ) -> Result<Expr> {
        let cannot = |detail: Option<(&'static str, Vec<errors::Arg>)>, at: i32| {
            let e = error!(
                sqlstate::CANNOT_COERCE,
                "cannot cast type %s to %s",
                self.format_type(RECORD),
                self.format_type(target)
            );
            self.pos(
                match detail {
                    Some((d, a)) => e.detail(d, a),
                    None => e,
                },
                at,
            )
        };
        let Expr::Row(row) = node else {
            return Err(cannot(None, location.max(node.location())));
        };
        let (base, basemod) = self.cat.base_type_and_typmod(target, -1);
        let relid = self.cat.typ(base).map_or(0, |t| t.typrelid);
        let mut args = row.args.into_iter();
        let mut newargs = Vec::new();
        let mut ucolno = 1;
        for att in self.cat.columns(relid) {
            if att.attisdropped {
                newargs.push(super::null_const(INT4));
                continue;
            }
            let Some(expr) = args.next() else {
                return Err(cannot(
                    Some(("Input has too few columns.", vec![])),
                    location.max(row.location.0),
                ));
            };
            let exprtype = expr.typ();
            let eloc = expr.location();
            match self.coerce_to_target_type(
                expr,
                exprtype,
                att.atttypid,
                att.atttypmod,
                cc,
                CoercionForm::ImplicitCast,
                -1,
            )? {
                Some(e) => newargs.push(e),
                None => {
                    return Err(cannot(
                        Some((
                            "Cannot cast type %s to %s in column %d.",
                            errors::args![
                                self.format_type(exprtype),
                                self.format_type(att.atttypid),
                                ucolno
                            ],
                        )),
                        eloc,
                    ));
                }
            }
            ucolno += 1;
        }
        if args.next().is_some() {
            return Err(cannot(
                Some(("Input has too many columns.", vec![])),
                location.max(row.location.0),
            ));
        }
        let mut rowexpr = Expr::Row(RowExpr {
            args: newargs,
            row_typeid: base,
            row_format: cformat,
            colnames: Vec::new(),
            wholerow: Default::default(),
            location: Loc(location),
        });
        // a domain target applies its constraints
        if base != target {
            if let Expr::Row(r) = &mut rowexpr {
                r.row_format = CoercionForm::ImplicitCast;
            }
            rowexpr =
                self.coerce_to_domain(rowexpr, base, basemod, target, cc, cformat, location, false);
        }
        Ok(rowexpr)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_coercion_expression(
        &self,
        node: Expr,
        path: Path,
        target: Oid,
        typmod: i32,
        cc: CoercionContext,
        cformat: CoercionForm,
        location: i32,
    ) -> Result<Expr> {
        match path {
            Path::Func(funcid) => {
                let nargs = self.cat.proc(funcid).map_or(1, |p| p.pronargs);
                let mut args = vec![node];
                if nargs >= 2 {
                    args.push(Expr::Const(Const {
                        consttype: INT4,
                        consttypmod: -1,
                        constcollid: 0,
                        constlen: 4,
                        value: Some(types::Datum::from_i32(typmod)),
                        location: Loc(-1),
                    }));
                }
                if nargs == 3 {
                    args.push(Expr::Const(Const {
                        consttype: BOOL,
                        consttypmod: -1,
                        constcollid: 0,
                        constlen: 1,
                        value: Some(types::Datum::from_bool(cc == CoercionContext::Explicit)),
                        location: Loc(-1),
                    }));
                }
                Ok(Expr::Func(FuncExpr {
                    syn: Default::default(),
                    funcid,
                    funcresulttype: target,
                    funcretset: false,
                    funcvariadic: false,
                    funcformat: cformat,
                    funccollid: 0,
                    inputcollid: 0,
                    args,
                    location: Loc(location),
                }))
            }
            Path::ViaIO => Ok(Expr::CoerceViaIO(CoerceViaIO {
                arg: Box::new(node),
                resulttype: target,
                resultcollid: 0,
                coerceformat: cformat,
                location: Loc(location),
            })),
            Path::ArrayCoerce => {
                // Each element (a CaseTestExpr) coerced to the target's
                // element type.
                let src = self.cat.base_type(node.typ());
                let src_elem = self.cat.element_type(src);
                let ctest = Expr::CaseTest(CaseTestExpr {
                    type_id: src_elem,
                    type_mod: node.typmod(),
                    collation: 0,
                });
                let target_elem = self.cat.element_type(target);
                let elemexpr = self
                    .coerce_to_target_type(
                        ctest,
                        src_elem,
                        target_elem,
                        typmod,
                        cc,
                        cformat,
                        location,
                    )?
                    .ok_or_else(|| {
                        error!(
                            sqlstate::INTERNAL_ERROR,
                            "failed to coerce array element type as expected"
                        )
                    })?;
                Ok(Expr::ArrayCoerce(ArrayCoerceExpr {
                    arg: Box::new(node),
                    resulttypmod: elemexpr.typmod(),
                    elemexpr: Box::new(elemexpr),
                    resulttype: target,
                    resultcollid: 0,
                    coerceformat: cformat,
                    location: Loc(location),
                }))
            }
            _ => Err(super::not_supported("array coercion")),
        }
    }

    /// `coerce_to_domain`: `arg` (of the base type) checked against the
    /// constraints of domain `typ`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn coerce_to_domain(
        &self,
        mut arg: Expr,
        base: Oid,
        basemod: i32,
        typ: Oid,
        cc: CoercionContext,
        cformat: CoercionForm,
        location: i32,
        hide_input: bool,
    ) -> Expr {
        if base == typ {
            return arg;
        }
        if hide_input {
            hide_coercion_node(&mut arg);
        }
        let arg = self
            .coerce_type_typmod(
                arg.clone(),
                base,
                basemod,
                cc,
                CoercionForm::ImplicitCast,
                location,
                false,
            )
            .unwrap_or(arg);
        Expr::CoerceToDomain(CoerceToDomain {
            arg: Box::new(arg),
            resulttype: typ,
            resulttypmod: -1,
            resultcollid: 0,
            coercionformat: cformat,
            location: Loc(location),
        })
    }

    /// `coerce_type_typmod`.
    #[allow(clippy::too_many_arguments)]
    fn coerce_type_typmod(
        &self,
        node: Expr,
        target: Oid,
        typmod: i32,
        cc: CoercionContext,
        cformat: CoercionForm,
        location: i32,
        hide_input: bool,
    ) -> Result<Expr> {
        if typmod == node.typmod() {
            return Ok(node);
        }
        let mut node = node;
        if hide_input {
            hide_coercion_node(&mut node);
        }
        let path = if typmod < 0 {
            Path::None
        } else {
            self.find_typmod_coercion_function(target)
        };
        if path != Path::None {
            self.build_coercion_expression(node, path, target, typmod, cc, cformat, location)
        } else {
            // applyRelabelType: stacked relabels collapse to the top one.
            let mut node = node;
            while let Expr::Relabel(r) = node {
                node = *r.arg;
            }
            Ok(match node {
                Expr::Const(mut c) => {
                    c.consttype = target;
                    c.consttypmod = typmod;
                    Expr::Const(c)
                }
                n if n.typ() == target && n.typmod() == typmod => n,
                n => relabel(n, target, typmod, cformat, location),
            })
        }
    }

    /// `coerce_to_target_type`: `None` if there is no coercion.
    #[allow(clippy::too_many_arguments)]
    pub fn coerce_to_target_type(
        &self,
        expr: Expr,
        exprtype: Oid,
        target: Oid,
        typmod: i32,
        cc: CoercionContext,
        cformat: CoercionForm,
        location: i32,
    ) -> Result<Option<Expr>> {
        if !self.can_coerce_type(&[exprtype], &[target], cc) {
            return Ok(None);
        }
        // A COLLATE at the top is set aside and put back on top of the result.
        let mut expr = expr;
        let mut top = None;
        while let Expr::Collate(c) = expr {
            expr = *c.arg;
            top.get_or_insert((c.coll_oid, c.location));
        }
        let orig = expr.clone();
        let result = self.coerce_type(expr, exprtype, target, typmod, cc, cformat, location)?;
        let hide = result != orig && !matches!(result, Expr::Const(_));
        let result =
            self.coerce_type_typmod(result, target, typmod, cc, cformat, location, hide)?;
        Ok(Some(match top {
            Some((coll_oid, location))
                if self.cat.typ(target).is_some_and(|t| t.typcollation != 0) =>
            {
                Expr::Collate(CollateExpr {
                    arg: Box::new(result),
                    coll_oid,
                    location,
                })
            }
            _ => result,
        }))
    }

    /// `coerce_to_boolean`.
    pub fn coerce_to_boolean(&self, node: Expr, construct: &str) -> Result<Expr> {
        let t = node.typ();
        if t == BOOL {
            return Ok(node);
        }
        let loc = node.location();
        match self.coerce_to_target_type(
            node,
            t,
            BOOL,
            -1,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(n) => Ok(n),
            None => Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "argument of %s must be type %s, not type %s",
                    construct,
                    "boolean",
                    self.format_type(t)
                ),
                loc,
            )),
        }
    }

    /// `coerce_to_specific_type`.
    pub fn coerce_to_specific_type(
        &self,
        node: Expr,
        target: Oid,
        construct: &str,
    ) -> Result<Expr> {
        let t = node.typ();
        if t == target {
            return Ok(node);
        }
        let loc = node.location();
        match self.coerce_to_target_type(
            node,
            t,
            target,
            -1,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(n) => Ok(n),
            None => Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "argument of %s must be type %s, not type %s",
                    construct,
                    self.format_type(target),
                    self.format_type(t)
                ),
                loc,
            )),
        }
    }

    /// `select_common_type`. `context: None` returns 0 on a category
    /// mismatch instead of erroring.
    pub fn select_common_type(&self, exprs: &[&Expr], context: Option<&str>) -> Result<Oid> {
        let mut ptype = exprs[0].typ();
        if ptype != UNKNOWN && exprs[1..].iter().all(|e| e.typ() == ptype) {
            return Ok(ptype);
        }
        ptype = self.cat.base_type(ptype);
        let (mut pcategory, mut ppreferred) = self.category(ptype);
        for e in &exprs[1..] {
            let ntype = self.cat.base_type(e.typ());
            if ntype == UNKNOWN || ntype == ptype {
                continue;
            }
            let (ncategory, npreferred) = self.category(ntype);
            if ptype == UNKNOWN {
                (ptype, pcategory, ppreferred) = (ntype, ncategory, npreferred);
            } else if ncategory != pcategory {
                let Some(context) = context else {
                    return Ok(0);
                };
                return Err(self.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "%s types %s and %s cannot be matched",
                        context,
                        self.format_type(ptype),
                        self.format_type(ntype)
                    ),
                    e.location(),
                ));
            } else if !ppreferred
                && self.can_coerce_type(&[ptype], &[ntype], CoercionContext::Implicit)
                && !self.can_coerce_type(&[ntype], &[ptype], CoercionContext::Implicit)
            {
                (ptype, pcategory, ppreferred) = (ntype, ncategory, npreferred);
            }
        }
        Ok(if ptype == UNKNOWN { TEXT } else { ptype })
    }

    /// `select_common_type_from_oids`.
    pub fn select_common_type_from_oids(&self, oids: &[Oid], noerror: bool) -> Result<Oid> {
        let mut ptype = oids[0];
        let mut i = 1;
        if ptype != UNKNOWN {
            while i < oids.len() && oids[i] == ptype {
                i += 1;
            }
            if i == oids.len() {
                return Ok(ptype);
            }
        }
        ptype = self.cat.base_type(ptype);
        let (mut pcategory, mut ppreferred) = self.category(ptype);
        for &o in &oids[i..] {
            let ntype = self.cat.base_type(o);
            if ntype == UNKNOWN || ntype == ptype {
                continue;
            }
            let (ncategory, npreferred) = self.category(ntype);
            if ptype == UNKNOWN {
                (ptype, pcategory, ppreferred) = (ntype, ncategory, npreferred);
            } else if ncategory != pcategory {
                if noerror {
                    return Ok(0);
                }
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "argument types %s and %s cannot be matched",
                    self.format_type(ptype),
                    self.format_type(ntype)
                ));
            } else if !ppreferred
                && self.can_coerce_type(&[ptype], &[ntype], CoercionContext::Implicit)
                && !self.can_coerce_type(&[ntype], &[ptype], CoercionContext::Implicit)
            {
                (ptype, pcategory, ppreferred) = (ntype, ncategory, npreferred);
            }
        }
        Ok(if ptype == UNKNOWN { TEXT } else { ptype })
    }

    /// `verify_common_type_from_oids`.
    fn verify_common_type_from_oids(&self, common: Oid, oids: &[Oid]) -> bool {
        oids.iter()
            .all(|&t| self.can_coerce_type(&[t], &[common], CoercionContext::Implicit))
    }

    /// `verify_common_type`.
    pub fn verify_common_type(&self, common: Oid, exprs: &[&Expr]) -> bool {
        exprs
            .iter()
            .all(|e| self.can_coerce_type(&[e.typ()], &[common], CoercionContext::Implicit))
    }

    /// `coerce_to_common_type`.
    pub fn coerce_to_common_type(&self, node: Expr, target: Oid, context: &str) -> Result<Expr> {
        let input = node.typ();
        if input == target {
            return Ok(node);
        }
        if self.can_coerce_type(&[input], &[target], CoercionContext::Implicit) {
            self.coerce_type(
                node,
                input,
                target,
                -1,
                CoercionContext::Implicit,
                CoercionForm::ImplicitCast,
                -1,
            )
        } else {
            let loc = node.location();
            Err(self.pos(
                error!(
                    sqlstate::CANNOT_COERCE,
                    "%s could not convert type %s to %s",
                    context,
                    self.format_type(input),
                    self.format_type(target)
                ),
                loc,
            ))
        }
    }

    /// `check_generic_type_consistency`.
    pub fn check_generic_type_consistency(&self, actual: &[Oid], declared: &[Oid]) -> bool {
        let mut elem: Oid = 0;
        let mut array: Oid = 0;
        let (mut range, mut multirange): (Oid, Oid) = (0, 0);
        let (mut have_anynonarray, mut have_anyenum, mut have_anycompatible_nonarray) =
            (false, false, false);
        let mut anycompatible: Vec<Oid> = Vec::new();
        let (mut acr, mut acr_elem, mut acm, mut acm_range) = (0, 0, 0, 0);
        for (&decl, &act) in declared.iter().zip(actual) {
            match decl {
                ANYELEMENT | ANYNONARRAY | ANYENUM => {
                    have_anynonarray |= decl == ANYNONARRAY;
                    have_anyenum |= decl == ANYENUM;
                    if act == UNKNOWN {
                        continue;
                    }
                    if elem != 0 && act != elem {
                        return false;
                    }
                    elem = act;
                }
                ANYARRAY => {
                    if act == UNKNOWN {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    if array != 0 && act != array {
                        return false;
                    }
                    array = act;
                }
                ANYRANGE | ANYMULTIRANGE => {
                    if act == UNKNOWN {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    let slot = if decl == ANYRANGE {
                        &mut range
                    } else {
                        &mut multirange
                    };
                    if *slot != 0 && act != *slot {
                        return false;
                    }
                    *slot = act;
                }
                ANYCOMPATIBLERANGE => {
                    if act == UNKNOWN {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    if acr != 0 {
                        if acr != act {
                            return false;
                        }
                    } else {
                        acr = act;
                        acr_elem = self.cat.get_range_subtype(act);
                        if acr_elem == 0 {
                            return false;
                        }
                        anycompatible.push(acr_elem);
                    }
                }
                ANYCOMPATIBLEMULTIRANGE => {
                    if act == UNKNOWN {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    if acm != 0 {
                        if acm != act {
                            return false;
                        }
                    } else {
                        acm = act;
                        acm_range = self.cat.get_multirange_range(act);
                        if acm_range == 0 {
                            return false;
                        }
                    }
                }
                ANYCOMPATIBLE | ANYCOMPATIBLENONARRAY => {
                    have_anycompatible_nonarray |= decl == ANYCOMPATIBLENONARRAY;
                    if act == UNKNOWN {
                        continue;
                    }
                    anycompatible.push(act);
                }
                ANYCOMPATIBLEARRAY => {
                    if act == UNKNOWN {
                        continue;
                    }
                    let e = self.cat.element_type(self.cat.base_type(act));
                    if e == 0 {
                        return false;
                    }
                    anycompatible.push(e);
                }
                _ => {}
            }
        }
        if array != 0 && array != ANYARRAY {
            let e = self.cat.element_type(array);
            if e == 0 {
                return false;
            }
            if elem == 0 {
                elem = e;
            } else if e != elem {
                return false;
            }
        }
        if multirange != 0 {
            let r = self.cat.get_multirange_range(multirange);
            if r == 0 {
                return false;
            }
            if range == 0 {
                range = r;
            } else if r != range {
                return false;
            }
        }
        if range != 0 {
            let e = self.cat.get_range_subtype(range);
            if e == 0 {
                return false;
            }
            if elem == 0 {
                elem = e;
            } else if e != elem {
                return false;
            }
        }
        if have_anynonarray && self.is_array_domain(elem) {
            return false;
        }
        if have_anyenum && self.cat.typ(elem).is_none_or(|t| t.typtype != b'e') {
            return false;
        }
        if acm != 0 {
            if acr != 0 {
                if acm_range != acr {
                    return false;
                }
            } else {
                acr = acm_range;
                acr_elem = self.cat.get_range_subtype(acr);
                if acr_elem == 0 {
                    return false;
                }
                anycompatible.push(acr_elem);
            }
        }
        if !anycompatible.is_empty() {
            let Ok(t) = self.select_common_type_from_oids(&anycompatible, true) else {
                return false;
            };
            if t == 0 || !self.verify_common_type_from_oids(t, &anycompatible) {
                return false;
            }
            if have_anycompatible_nonarray && self.is_array_domain(t) {
                return false;
            }
            if acr_elem != 0 && acr_elem != t {
                return false;
            }
        }
        true
    }

    /// `enforce_generic_type_consistency` with `allow_poly = false`:
    /// resolve polymorphic declared argument types (in place) and the
    /// result type. ponytail: the anycompatiblerange family errors out.
    pub fn enforce_generic_type_consistency(
        &self,
        actual: &[Oid],
        declared: &mut [Oid],
        rettype: Oid,
    ) -> Result<Oid> {
        self.enforce_generic_type_consistency_poly(actual, declared, rettype, false)
    }

    /// `enforce_generic_type_consistency`; `allow_poly`: the actual types
    /// may be polymorphic too (CREATE AGGREGATE's support functions), and
    /// the result may stay polymorphic.
    pub fn enforce_generic_type_consistency_poly(
        &self,
        actual: &[Oid],
        declared: &mut [Oid],
        rettype: Oid,
        allow_poly: bool,
    ) -> Result<Oid> {
        let fmt = |t| self.format_type(t);
        let mut have_poly_anycompatible = false;
        let mut have_poly_unknowns = false;
        let mut elem: Oid = 0;
        let mut array: Oid = 0;
        let (mut range, mut multirange): (Oid, Oid) = (0, 0);
        let mut have_anymultirange = rettype == ANYMULTIRANGE;
        let mut anycompatible_t: Oid = 0;
        let mut anycompatible_array: Oid = 0;
        let (mut acr, mut acr_elem, mut acm, mut acm_range) = (0, 0, 0, 0);
        let mut have_acr = rettype == ANYCOMPATIBLERANGE;
        let mut have_acm = rettype == ANYCOMPATIBLEMULTIRANGE;
        let mut have_anynonarray = rettype == ANYNONARRAY;
        let mut have_anyenum = rettype == ANYENUM;
        let mut have_anycompatible_nonarray = rettype == ANYCOMPATIBLENONARRAY;
        let mut have_anycompatible_array = rettype == ANYCOMPATIBLEARRAY;
        let mut n_poly = 0;
        let mut anycompatible: Vec<Oid> = Vec::new();
        for (&decl, &act) in declared.iter().zip(actual) {
            match decl {
                ANYELEMENT | ANYNONARRAY | ANYENUM => {
                    n_poly += 1;
                    have_anynonarray |= decl == ANYNONARRAY;
                    have_anyenum |= decl == ANYENUM;
                    if act == UNKNOWN {
                        have_poly_unknowns = true;
                        continue;
                    }
                    if allow_poly && decl == act {
                        continue;
                    }
                    if elem != 0 && act != elem {
                        return mismatch(
                            error!(
                                sqlstate::DATATYPE_MISMATCH,
                                "arguments declared \"%s\" are not all alike", "anyelement"
                            )
                            .detail("%s versus %s", errors::args![fmt(elem), fmt(act)]),
                        );
                    }
                    elem = act;
                }
                ANYARRAY => {
                    n_poly += 1;
                    if act == UNKNOWN {
                        have_poly_unknowns = true;
                        continue;
                    }
                    if allow_poly && decl == act {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    if array != 0 && act != array {
                        return mismatch(
                            error!(
                                sqlstate::DATATYPE_MISMATCH,
                                "arguments declared \"%s\" are not all alike", "anyarray"
                            )
                            .detail("%s versus %s", errors::args![fmt(array), fmt(act)]),
                        );
                    }
                    array = act;
                }
                ANYRANGE | ANYMULTIRANGE => {
                    n_poly += 1;
                    have_anymultirange |= decl == ANYMULTIRANGE;
                    if act == UNKNOWN {
                        have_poly_unknowns = true;
                        continue;
                    }
                    if allow_poly && decl == act {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    let (slot, name) = if decl == ANYRANGE {
                        (&mut range, "anyrange")
                    } else {
                        (&mut multirange, "anymultirange")
                    };
                    if *slot != 0 && act != *slot {
                        return mismatch(
                            error!(
                                sqlstate::DATATYPE_MISMATCH,
                                "arguments declared \"%s\" are not all alike", name
                            )
                            .detail("%s versus %s", errors::args![fmt(*slot), fmt(act)]),
                        );
                    }
                    *slot = act;
                }
                ANYCOMPATIBLE | ANYCOMPATIBLENONARRAY => {
                    have_poly_anycompatible = true;
                    have_anycompatible_nonarray |= decl == ANYCOMPATIBLENONARRAY;
                    if act == UNKNOWN {
                        continue;
                    }
                    if allow_poly && decl == act {
                        continue;
                    }
                    anycompatible.push(act);
                }
                ANYCOMPATIBLEARRAY => {
                    have_poly_anycompatible = true;
                    have_anycompatible_array = true;
                    if act == UNKNOWN {
                        continue;
                    }
                    if allow_poly && decl == act {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    let e = self.cat.element_type(act);
                    if e == 0 {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "argument declared %s is not an array but type %s",
                            "anycompatiblearray",
                            fmt(act)
                        ));
                    }
                    anycompatible.push(e);
                }
                ANYCOMPATIBLERANGE | ANYCOMPATIBLEMULTIRANGE => {
                    have_poly_anycompatible = true;
                    let is_range = decl == ANYCOMPATIBLERANGE;
                    let (name, kind) = if is_range {
                        have_acr = true;
                        ("anycompatiblerange", "a range")
                    } else {
                        have_acm = true;
                        ("anycompatiblemultirange", "a multirange")
                    };
                    if act == UNKNOWN {
                        continue;
                    }
                    if allow_poly && decl == act {
                        continue;
                    }
                    let act = self.cat.base_type(act);
                    let slot = if is_range { &mut acr } else { &mut acm };
                    if *slot != 0 {
                        if *slot != act {
                            return mismatch(
                                error!(
                                    sqlstate::DATATYPE_MISMATCH,
                                    "arguments declared \"%s\" are not all alike", name
                                )
                                .detail("%s versus %s", errors::args![fmt(*slot), fmt(act)]),
                            );
                        }
                        continue;
                    }
                    *slot = act;
                    let sub = if is_range {
                        self.cat.get_range_subtype(act)
                    } else {
                        self.cat.get_multirange_range(act)
                    };
                    if sub == 0 {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "argument declared %s is not %s type but type %s",
                            name,
                            kind,
                            fmt(act)
                        ));
                    }
                    if is_range {
                        acr_elem = sub;
                        anycompatible.push(sub);
                    } else {
                        acm_range = sub;
                    }
                }
                _ => {}
            }
        }
        if n_poly == 0 && !have_poly_anycompatible {
            return Ok(rettype);
        }
        if n_poly > 0 {
            if array != 0 {
                let array_elem = if array == ANYARRAY {
                    if n_poly != 1 || (rettype != ANYARRAY && is_family1(rettype)) {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "cannot determine element type of \"anyarray\" argument"
                        ));
                    }
                    ANYELEMENT
                } else {
                    let e = self.cat.element_type(array);
                    if e == 0 {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "argument declared %s is not an array but type %s",
                            "anyarray",
                            fmt(array)
                        ));
                    }
                    e
                };
                if elem == 0 {
                    elem = array_elem;
                } else if array_elem != elem {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "argument declared %s is not consistent with argument declared %s",
                        "anyarray",
                        "anyelement"
                    )
                    .detail("%s versus %s", errors::args![fmt(array), fmt(elem)]));
                }
            }
            if multirange != 0 {
                let r = self.cat.get_multirange_range(multirange);
                if r == 0 {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "argument declared %s is not a multirange type but type %s",
                        "anymultirange",
                        fmt(multirange)
                    ));
                }
                if range == 0 {
                    range = r;
                } else if r != range {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "argument declared %s is not consistent with argument declared %s",
                        "anymultirange",
                        "anyrange"
                    )
                    .detail("%s versus %s", errors::args![fmt(multirange), fmt(range)]));
                }
            } else if have_anymultirange && range != 0 {
                multirange = self.cat.get_range_multirange(range);
            }
            if range != 0 {
                let e = self.cat.get_range_subtype(range);
                if e == 0 {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "argument declared %s is not a range type but type %s",
                        "anyrange",
                        fmt(range)
                    ));
                }
                if elem == 0 {
                    elem = e;
                } else if e != elem {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "argument declared %s is not consistent with argument declared %s",
                        "anyrange",
                        "anyelement"
                    )
                    .detail("%s versus %s", errors::args![fmt(range), fmt(elem)]));
                }
            }
            if elem == 0 && allow_poly {
                elem = ANYELEMENT;
                array = ANYARRAY;
                range = ANYRANGE;
                multirange = ANYMULTIRANGE;
            }
            if elem == 0 {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "could not determine polymorphic type because input has type %s", "unknown"
                ));
            }
            if have_anynonarray && elem != ANYELEMENT && self.is_array_domain(elem) {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "type matched to anynonarray is an array type: %s",
                    fmt(elem)
                ));
            }
            if have_anyenum
                && elem != ANYELEMENT
                && self.cat.typ(elem).is_none_or(|t| t.typtype != b'e')
            {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "type matched to anyenum is not an enum type: %s",
                    fmt(elem)
                ));
            }
        }
        if have_poly_anycompatible {
            if acm != 0 {
                if acr != 0 {
                    if acm_range != acr {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "argument declared %s is not consistent with argument declared %s",
                            "anycompatiblemultirange",
                            "anycompatiblerange"
                        )
                        .detail("%s versus %s", errors::args![fmt(acm), fmt(acr)]));
                    }
                } else {
                    acr = acm_range;
                    acr_elem = self.cat.get_range_subtype(acr);
                    if acr_elem == 0 {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "argument declared %s is not a multirange type but type %s",
                            "anycompatiblemultirange",
                            fmt(acm)
                        ));
                    }
                    have_acr = true;
                    anycompatible.push(acr_elem);
                }
            } else if have_acm && acr != 0 {
                acm = self.cat.get_range_multirange(acr);
            }
            let unknown_err = |name: &str| {
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "could not determine polymorphic type %s because input has type %s",
                    name,
                    "unknown"
                )
            };
            if !anycompatible.is_empty() {
                anycompatible_t = self.select_common_type_from_oids(&anycompatible, false)?;
                if !self.verify_common_type_from_oids(anycompatible_t, &anycompatible) {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "arguments of anycompatible family cannot be cast to a common type"
                    ));
                }
                if have_anycompatible_array {
                    anycompatible_array = self.array_type(anycompatible_t);
                    if anycompatible_array == 0 {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "could not find array type for data type %s",
                            fmt(anycompatible_t)
                        ));
                    }
                }
                if have_acr {
                    if acr == 0 {
                        return Err(unknown_err("anycompatiblerange"));
                    }
                    if acr_elem != anycompatible_t {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "anycompatiblerange type %s does not match anycompatible type %s",
                            fmt(acr),
                            fmt(anycompatible_t)
                        ));
                    }
                }
                if have_acm {
                    if acm == 0 {
                        return Err(unknown_err("anycompatiblemultirange"));
                    }
                    if acr_elem != anycompatible_t {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "anycompatiblemultirange type %s does not match anycompatible type %s",
                            fmt(acm),
                            fmt(anycompatible_t)
                        ));
                    }
                }
                if have_anycompatible_nonarray && self.is_array_domain(anycompatible_t) {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "type matched to anycompatiblenonarray is an array type: %s",
                        fmt(anycompatible_t)
                    ));
                }
            } else if allow_poly {
                anycompatible_t = ANYCOMPATIBLE;
                anycompatible_array = ANYCOMPATIBLEARRAY;
                acr = ANYCOMPATIBLERANGE;
                acm = ANYCOMPATIBLEMULTIRANGE;
            } else {
                anycompatible_t = TEXT;
                anycompatible_array = TEXTARRAY;
                if have_acr {
                    return Err(unknown_err("anycompatiblerange"));
                }
                if have_acm {
                    return Err(unknown_err("anycompatiblemultirange"));
                }
            }
            for d in declared.iter_mut() {
                match *d {
                    ANYCOMPATIBLE | ANYCOMPATIBLENONARRAY => *d = anycompatible_t,
                    ANYCOMPATIBLEARRAY => *d = anycompatible_array,
                    ANYCOMPATIBLERANGE => *d = acr,
                    ANYCOMPATIBLEMULTIRANGE => *d = acm,
                    _ => {}
                }
            }
        }
        if have_poly_unknowns {
            for (d, &act) in declared.iter_mut().zip(actual) {
                if act != UNKNOWN {
                    continue;
                }
                match *d {
                    ANYELEMENT | ANYNONARRAY | ANYENUM => *d = elem,
                    ANYARRAY => {
                        if array == 0 {
                            array = self.array_type(elem);
                            if array == 0 {
                                return Err(error!(
                                    sqlstate::UNDEFINED_OBJECT,
                                    "could not find array type for data type %s",
                                    fmt(elem)
                                ));
                            }
                        }
                        *d = array;
                    }
                    ANYRANGE | ANYMULTIRANGE => {
                        let (t, name) = if *d == ANYRANGE {
                            (range, "anyrange")
                        } else {
                            (multirange, "anymultirange")
                        };
                        if t == 0 {
                            return Err(error!(
                                sqlstate::DATATYPE_MISMATCH,
                                "could not determine polymorphic type %s because input has type %s",
                                name,
                                "unknown"
                            ));
                        }
                        *d = t;
                    }
                    _ => {}
                }
            }
        }
        Ok(match rettype {
            ANYRANGE | ANYMULTIRANGE => {
                let (t, name) = if rettype == ANYRANGE {
                    (range, "anyrange")
                } else {
                    (multirange, "anymultirange")
                };
                if t == 0 {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "could not determine polymorphic type %s because input has type %s",
                        name,
                        "unknown"
                    ));
                }
                t
            }
            ANYELEMENT | ANYNONARRAY | ANYENUM => elem,
            ANYARRAY => {
                if array == 0 {
                    array = self.array_type(elem);
                    if array == 0 {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "could not find array type for data type %s",
                            fmt(elem)
                        ));
                    }
                }
                array
            }
            ANYCOMPATIBLE | ANYCOMPATIBLENONARRAY => anycompatible_t,
            ANYCOMPATIBLEARRAY => anycompatible_array,
            ANYCOMPATIBLERANGE => acr,
            ANYCOMPATIBLEMULTIRANGE => acm,
            t => t,
        })
    }
}

fn relabel(node: Expr, t: Oid, typmod: i32, cformat: CoercionForm, location: i32) -> Expr {
    Expr::Relabel(RelabelType {
        arg: Box::new(node),
        resulttype: t,
        resulttypmod: typmod,
        resultcollid: 0,
        relabelformat: cformat,
        location: Loc(location),
    })
}

/// `hide_coercion_node`: mark a coercion as implicit.
fn hide_coercion_node(node: &mut Expr) {
    match node {
        Expr::Func(f) => f.funcformat = CoercionForm::ImplicitCast,
        Expr::Relabel(r) => r.relabelformat = CoercionForm::ImplicitCast,
        Expr::CoerceViaIO(c) => c.coerceformat = CoercionForm::ImplicitCast,
        Expr::ArrayCoerce(c) => c.coerceformat = CoercionForm::ImplicitCast,
        Expr::CoerceToDomain(c) => c.coercionformat = CoercionForm::ImplicitCast,
        _ => {}
    }
}

/// `strip_implicit_coercions` (nodeFuncs.c).
pub(crate) fn strip_implicit_coercions(e: &Expr) -> &Expr {
    match e {
        Expr::Func(f) if f.funcformat == CoercionForm::ImplicitCast => {
            strip_implicit_coercions(&f.args[0])
        }
        Expr::Relabel(r) if r.relabelformat == CoercionForm::ImplicitCast => {
            strip_implicit_coercions(&r.arg)
        }
        Expr::CoerceViaIO(c) if c.coerceformat == CoercionForm::ImplicitCast => {
            strip_implicit_coercions(&c.arg)
        }
        Expr::ArrayCoerce(c) if c.coerceformat == CoercionForm::ImplicitCast => {
            strip_implicit_coercions(&c.arg)
        }
        Expr::CoerceToDomain(c) if c.coercionformat == CoercionForm::ImplicitCast => {
            strip_implicit_coercions(&c.arg)
        }
        e => e,
    }
}
