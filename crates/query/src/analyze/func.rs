//! Operator and function resolution: src/backend/parser/parse_oper.c and
//! parse_func.c.

use super::coerce::{CoercionContext, INTERNAL, is_polymorphic};
use super::{Cx, TYPCATEGORY_STRING, not_supported};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::*;
use catalog::{FuncCandidate, FuncOpts, PgOperator, fgc, pseudo::ANY};
use errors::{PgError, Result, args, error, sqlstate};
use parser::ast::{self, CoercionForm};
use storage::Oid;
use types::typoid::BOOL;

/// `NameListToString`.
pub(crate) fn name_list(names: &[String]) -> String {
    names.join(".")
}

/// `FuncDetailCode` plus what `func_get_detail` returns with it.
enum FuncDetail {
    NotFound,
    Multiple,
    Coercion(Oid),
    Found {
        kind: u8,
        funcid: Oid,
        rettype: Oid,
        retset: bool,
        nvargs: usize,
        ndargs: usize,
        vatype: Oid,
        true_typeids: Vec<Oid>,
        /// Named notation: each call argument's parameter index.
        argnumbers: Option<Vec<usize>>,
    },
}

impl Cx<'_> {
    fn names<'n>(&self, names: &'n [String]) -> Vec<&'n str> {
        names.iter().map(String::as_str).collect()
    }

    /// `op_signature_string`.
    fn op_signature(&self, op: &[String], left: Oid, right: Oid) -> String {
        let mut s = String::new();
        if left != 0 {
            s.push_str(&self.format_type(left));
            s.push(' ');
        }
        s.push_str(&name_list(op));
        s.push(' ');
        s.push_str(&self.format_type(right));
        s
    }

    /// `func_signature_string`: `argnames` name the last arguments.
    fn func_signature(&self, name: &[String], argtypes: &[Oid], argnames: &[&str]) -> String {
        let numpos = argtypes.len() - argnames.len();
        let args: Vec<String> = argtypes
            .iter()
            .enumerate()
            .map(|(i, &t)| match i.checked_sub(numpos) {
                Some(k) => format!("{} => {}", argnames[k], self.format_type(t)),
                None => self.format_type(t),
            })
            .collect();
        format!("{}({})", name_list(name), args.join(", "))
    }

    /// `func_match_argtypes`: the candidates the inputs can be coerced
    /// to, in reverse order (upstream prepends).
    fn func_match_argtypes(&self, inputs: &[Oid], cands: Vec<FuncCandidate>) -> Vec<FuncCandidate> {
        let mut out: Vec<FuncCandidate> = cands
            .into_iter()
            .filter(|c| self.can_coerce_type(inputs, &c.args, CoercionContext::Implicit))
            .collect();
        out.reverse();
        out
    }

    /// `func_select_candidate`: pick among several candidates with the
    /// exact-match, preferred-type and unknown-category heuristics.
    fn func_select_candidate(
        &self,
        inputs: &[Oid],
        cands: Vec<FuncCandidate>,
    ) -> Option<FuncCandidate> {
        let nargs = inputs.len();
        let mut base: Vec<Oid> = inputs
            .iter()
            .map(|&t| {
                if t == UNKNOWN {
                    UNKNOWN
                } else {
                    self.cat.base_type(t)
                }
            })
            .collect();
        let nunknowns = base.iter().filter(|&&t| t == UNKNOWN).count();

        // Keep the candidates with the most exact matches.
        let keep_best = |cands: Vec<FuncCandidate>, score: &dyn Fn(&FuncCandidate) -> usize| {
            let mut best = 0;
            let mut out: Vec<FuncCandidate> = Vec::new();
            for c in cands {
                let n = score(&c);
                if n > best || out.is_empty() {
                    best = n;
                    out.clear();
                    out.push(c);
                } else if n == best {
                    out.push(c);
                }
            }
            out
        };
        let cands = keep_best(cands, &|c| {
            (0..nargs)
                .filter(|&i| base[i] != UNKNOWN && c.args[i] == base[i])
                .count()
        });
        if cands.len() == 1 {
            return cands.into_iter().next();
        }
        // Exact or preferred-type (same category) matches.
        let slot_category: Vec<u8> = base.iter().map(|&t| self.type_category(t)).collect();
        let cands = keep_best(cands, &|c| {
            (0..nargs)
                .filter(|&i| {
                    base[i] != UNKNOWN
                        && (c.args[i] == base[i] || self.is_preferred(slot_category[i], c.args[i]))
                })
                .count()
        });
        if cands.len() == 1 {
            return cands.into_iter().next();
        }
        if nunknowns == 0 {
            return None;
        }
        // Resolve the category of each unknown slot (STRING wins).
        let mut slot_category = slot_category;
        let mut slot_preferred = vec![false; nargs];
        let mut resolved = true;
        for i in 0..nargs {
            if base[i] != UNKNOWN {
                continue;
            }
            slot_category[i] = 0;
            let mut conflict = false;
            for c in &cands {
                let (cat, pref) = self.category(c.args[i]);
                if slot_category[i] == 0 {
                    slot_category[i] = cat;
                    slot_preferred[i] = pref;
                } else if cat == slot_category[i] {
                    slot_preferred[i] |= pref;
                } else if cat == TYPCATEGORY_STRING {
                    slot_category[i] = cat;
                    slot_preferred[i] = pref;
                } else {
                    conflict = true;
                }
            }
            if conflict && slot_category[i] != TYPCATEGORY_STRING {
                resolved = false;
                break;
            }
        }
        let mut cands = cands;
        if resolved {
            let kept: Vec<FuncCandidate> = cands
                .iter()
                .filter(|c| {
                    (0..nargs).all(|i| {
                        if base[i] != UNKNOWN {
                            return true;
                        }
                        let (cat, pref) = self.category(c.args[i]);
                        cat == slot_category[i] && (!slot_preferred[i] || pref)
                    })
                })
                .cloned()
                .collect();
            if !kept.is_empty() {
                cands = kept;
            }
            if cands.len() == 1 {
                return cands.into_iter().next();
            }
        }
        // Last gasp: unknowns take the one known type.
        if nunknowns < nargs {
            let mut known = UNKNOWN;
            for &t in &base {
                if t == UNKNOWN {
                    continue;
                }
                if known == UNKNOWN {
                    known = t;
                } else if known != t {
                    known = UNKNOWN;
                    break;
                }
            }
            if known != UNKNOWN {
                base.iter_mut().for_each(|t| *t = known);
                let mut found = None;
                for c in cands {
                    if self.can_coerce_type(&base, &c.args, CoercionContext::Implicit) {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(c);
                    }
                }
                return found;
            }
        }
        None
    }

    /// `oper_select_candidate`: `Ok(None)` = not found, `Err(())` = ambiguous.
    fn oper_select_candidate(
        &self,
        inputs: &[Oid],
        cands: Vec<FuncCandidate>,
    ) -> std::result::Result<Option<Oid>, ()> {
        let cands = self.func_match_argtypes(inputs, cands);
        match cands.len() {
            0 => Ok(None),
            1 => Ok(Some(cands[0].oid)),
            _ => self
                .func_select_candidate(inputs, cands)
                .map(|c| Some(c.oid))
                .ok_or(()),
        }
    }

    /// `binary_oper_exact`.
    fn binary_oper_exact(&self, op: &[&str], mut l: Oid, mut r: Oid) -> Result<Option<Oid>> {
        let mut was_unknown = false;
        if l == UNKNOWN && r != 0 {
            l = r;
            was_unknown = true;
        } else if r == UNKNOWN && l != 0 {
            r = l;
            was_unknown = true;
        }
        if let Some(o) = self.cat.oper_get_oprid(self.sp, op, l, r)? {
            return Ok(Some(o));
        }
        if was_unknown {
            let b = self.cat.base_type(l);
            if b != l {
                return self.cat.oper_get_oprid(self.sp, op, b, b);
            }
        }
        Ok(None)
    }

    /// `oper` (binary) or `left_oper` (prefix, `left == None`).
    pub fn oper(
        &self,
        op: &[String],
        left: Option<Oid>,
        right: Oid,
        location: i32,
    ) -> Result<&PgOperator> {
        let names = self.names(op);
        let pos = |e| self.pos(e, location);
        let mut flags = 0;
        let mut ambiguous = false;
        let found = match left {
            Some(l) => match self.binary_oper_exact(&names, l, right).map_err(pos)? {
                Some(o) => Some(o),
                None => {
                    let (c, f) = self
                        .cat
                        .oper_candidates(self.sp, &names, Some(b'b'), false)
                        .map_err(pos)?;
                    flags = f;
                    if c.is_empty() {
                        None
                    } else {
                        let (mut l, mut r) = (l, right);
                        if r == 0 {
                            r = l;
                        } else if l == 0 {
                            l = r;
                        }
                        match self.oper_select_candidate(&[l, r], c) {
                            Ok(o) => o,
                            Err(()) => {
                                ambiguous = true;
                                None
                            }
                        }
                    }
                }
            },
            None => match self
                .cat
                .oper_get_oprid(self.sp, &names, 0, right)
                .map_err(pos)?
            {
                Some(o) => Some(o),
                None => {
                    let (mut c, f) = self
                        .cat
                        .oper_candidates(self.sp, &names, Some(b'l'), false)
                        .map_err(pos)?;
                    flags = f;
                    for cand in &mut c {
                        cand.args = vec![cand.args[1]];
                    }
                    if c.is_empty() {
                        None
                    } else {
                        match self.oper_select_candidate(&[right], c) {
                            Ok(o) => o,
                            Err(()) => {
                                ambiguous = true;
                                None
                            }
                        }
                    }
                }
            },
        };
        if let Some(o) = found.and_then(|o| self.cat.oper(o)) {
            return Ok(o);
        }
        let sig = self.op_signature(op, left.unwrap_or(0), right);
        let e = if ambiguous {
            error!(
                sqlstate::AMBIGUOUS_FUNCTION,
                "operator is not unique: %s", sig
            )
            .detail("Could not choose a best candidate operator.", vec![])
            .hint("You might need to add explicit type casts.", vec![])
        } else {
            let e = error!(
                sqlstate::UNDEFINED_FUNCTION,
                "operator does not exist: %s", sig
            );
            oper_lookup_failure_details(e, flags, left.is_none() || left == Some(0))
        };
        Err(pos(e))
    }

    /// `make_op`: an operator call, arguments coerced.
    pub fn make_op(
        &self,
        op: &[String],
        ltree: Option<Expr>,
        rtree: Expr,
        location: i32,
    ) -> Result<OpExpr> {
        let o = self.make_op_any(op, ltree, rtree, location)?;
        if o.opretset {
            return Err(self.pos(not_supported("set-returning functions"), location));
        }
        Ok(o)
    }

    /// [`make_op`](Self::make_op) that also takes a set-returning operator.
    pub fn make_op_any(
        &self,
        op: &[String],
        ltree: Option<Expr>,
        rtree: Expr,
        location: i32,
    ) -> Result<OpExpr> {
        let rtype = rtree.typ();
        let ltype = ltree.as_ref().map(Expr::typ);
        let o = self.oper(op, ltype, rtype, location)?;
        if o.oprcode == 0 {
            return Err(self.pos(
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "operator is only a shell: %s",
                    self.op_signature(op, o.oprleft, o.oprright)
                ),
                location,
            ));
        }
        // (the argument types on the stack)
        let (mut args, actual, mut declared) = match ltree {
            None => (vec![rtree], [rtype, 0], [o.oprright, 0]),
            Some(l) => (
                vec![l, rtree],
                [ltype.unwrap(), rtype],
                [o.oprleft, o.oprright],
            ),
        };
        let n = args.len();
        let (actual, declared) = (&actual[..n], &mut declared[..n]);
        let rettype = self
            .enforce_generic_type_consistency(actual, declared, o.oprresult)
            .map_err(|e| self.pos(e, -1))?;
        self.check_internal(declared, rettype, location)?;
        self.make_fn_arguments(&mut args, actual, declared)?;
        let retset = self.cat.proc(o.oprcode).is_some_and(|p| p.proretset);
        Ok(OpExpr {
            kind: OpKind::Op,
            opno: o.oid,
            opfuncid: o.oprcode,
            opresulttype: rettype,
            opretset: retset,
            opcollid: 0,
            inputcollid: 0,
            args,
            location: Loc(location),
        })
    }

    /// `make_scalar_array_op`: `ltree op ANY/ALL (rtree)`.
    pub fn make_scalar_array_op(
        &self,
        op: &[String],
        use_or: bool,
        ltree: Expr,
        rtree: Expr,
        location: i32,
    ) -> Result<Expr> {
        let ltype = ltree.typ();
        let atype = rtree.typ();
        let rtype = if atype == UNKNOWN {
            UNKNOWN
        } else {
            let e = self.cat.element_type(self.cat.base_type(atype));
            if e == 0 {
                return Err(self.pos(
                    error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "op ANY/ALL (array) requires array on right side"
                    ),
                    location,
                ));
            }
            e
        };
        let o = self.oper(op, Some(ltype), rtype, location)?;
        if o.oprcode == 0 {
            return Err(self.pos(
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "operator is only a shell: %s",
                    self.op_signature(op, o.oprleft, o.oprright)
                ),
                location,
            ));
        }
        let mut declared = vec![o.oprleft, o.oprright];
        let rettype =
            self.enforce_generic_type_consistency(&[ltype, rtype], &mut declared, o.oprresult)?;
        if rettype != BOOL {
            return Err(self.pos(
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "op ANY/ALL (array) requires operator to yield boolean"
                ),
                location,
            ));
        }
        if self.cat.proc(o.oprcode).is_some_and(|p| p.proretset) {
            return Err(self.pos(
                error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "op ANY/ALL (array) requires operator not to return a set"
                ),
                location,
            ));
        }
        let res_atype = if is_polymorphic(declared[1]) {
            atype
        } else {
            let a = self.array_type(declared[1]);
            if a == 0 {
                return Err(self.pos(
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "could not find array type for data type %s",
                        self.format_type(declared[1])
                    ),
                    location,
                ));
            }
            a
        };
        let mut args = vec![ltree, rtree];
        self.make_fn_arguments(&mut args, &[ltype, atype], &[declared[0], res_atype])?;
        Ok(Expr::ScalarArrayOp(ScalarArrayOpExpr {
            opno: o.oid,
            opfuncid: o.oprcode,
            use_or,
            inputcollid: 0,
            args,
            location: Loc(location),
        }))
    }

    fn check_internal(&self, declared: &[Oid], rettype: Oid, location: i32) -> Result<()> {
        if declared.contains(&INTERNAL) {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "functions accepting type \"%s\" cannot be called explicitly", "internal"
                ),
                location,
            ));
        }
        if rettype == INTERNAL {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "functions returning type \"%s\" cannot be called explicitly", "internal"
                ),
                location,
            ));
        }
        Ok(())
    }

    /// `make_fn_arguments`: coerce each argument to its declared type.
    /// `unify_hypothetical_args`: each hypothetical direct argument and its
    /// aggregated argument coerced to a common type where declared `any`;
    /// the argument types after.
    fn unify_hypothetical_args(
        &self,
        fargs: &mut [Expr],
        declared: &[Oid],
        naggregated: usize,
    ) -> Result<Vec<Oid>> {
        let ndirect = fargs.len() - naggregated;
        let Some(nonhyp) = ndirect.checked_sub(naggregated) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "incorrect number of arguments to hypothetical-set aggregate"
            ));
        };
        for h in nonhyp..ndirect {
            let a = ndirect + (h - nonhyp);
            if declared[h] != declared[a] {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "hypothetical-set aggregate has inconsistent declared argument types"
                ));
            }
            if declared[h] != ANY {
                continue;
            }
            let t = self.select_common_type(&[&fargs[a], &fargs[h]], Some("WITHIN GROUP"))?;
            // select_common_typmod
            let typmod = if fargs[a].typ() == t
                && fargs[h].typ() == t
                && fargs[a].typmod() == fargs[h].typmod()
            {
                fargs[a].typmod()
            } else {
                -1
            };
            for i in [h, a] {
                let e = fargs[i].clone();
                let from = e.typ();
                fargs[i] = self.coerce_type(
                    e,
                    from,
                    t,
                    typmod,
                    CoercionContext::Implicit,
                    CoercionForm::ImplicitCast,
                    -1,
                )?;
            }
        }
        Ok(fargs.iter().map(Expr::typ).collect())
    }

    pub(crate) fn make_fn_arguments(
        &self,
        args: &mut [Expr],
        actual: &[Oid],
        declared: &[Oid],
    ) -> Result<()> {
        for (i, a) in args.iter_mut().enumerate() {
            if actual[i] != declared[i] {
                // A named argument's own expression is coerced.
                let a = match a {
                    Expr::NamedArg(na) => &mut na.arg,
                    a => a,
                };
                let e = std::mem::replace(a, super::null_const(UNKNOWN));
                *a = self.coerce_type(
                    e,
                    actual[i],
                    declared[i],
                    -1,
                    CoercionContext::Implicit,
                    CoercionForm::ImplicitCast,
                    -1,
                )?;
            }
        }
        Ok(())
    }

    /// `get_base_element_type`.
    fn cx_base_element_type(&self, t: Oid) -> Oid {
        self.cat.element_type(self.cat.base_type(t))
    }

    /// `FuncNameAsType`: a type named like the function, for
    /// `typename(arg)` casts.
    // matches src/backend/parser/parse_func.c FuncNameAsType: temp_ok =
    // false, so an unqualified name skips pg_temp as functions do
    fn func_name_as_type(&self, names: &[&str]) -> Option<Oid> {
        let t = match names {
            [name] => {
                (self.sp.path.iter())
                    .filter(|&&n| Some(n) != self.sp.temp)
                    .find_map(|&n| self.cat.typ_by_name(name, n))?
                    .oid
            }
            _ => self
                .cat
                .lookup_type_name(self.sp, names, false, true)
                .ok()??,
        };
        let t = self.cat.typ(t)?;
        (t.typisdefined && t.typrelid == 0).then_some(t.oid)
    }

    /// `func_get_detail` as pg_aggregate.c's `lookup_agg_function` calls
    /// it (positional, VARIADIC not expanded): a normal function's
    /// (oid, result type, returns a set, variadic type, declared types).
    #[allow(clippy::type_complexity)]
    pub(crate) fn agg_func_detail(
        &self,
        names: &[String],
        argtypes: &[Oid],
    ) -> Result<Option<(Oid, Oid, bool, Oid, Vec<Oid>)>> {
        let fargs: Vec<Expr> = argtypes.iter().map(|&t| super::null_const(t)).collect();
        let mut flags = 0;
        Ok(
            match self.func_get_detail(names, &fargs, &[], argtypes, false, false, &mut flags)? {
                FuncDetail::Found {
                    kind: b'f',
                    funcid,
                    rettype,
                    retset,
                    vatype,
                    true_typeids,
                    ..
                } => Some((funcid, rettype, retset, vatype, true_typeids)),
                _ => None,
            },
        )
    }

    /// `func_get_detail`.
    #[allow(clippy::too_many_arguments)]
    fn func_get_detail(
        &self,
        funcname: &[String],
        fargs: &[Expr],
        argnames: &[&str],
        argtypes: &[Oid],
        expand_variadic: bool,
        include_out_arguments: bool,
        flags: &mut u32,
    ) -> Result<FuncDetail> {
        let names = self.names(funcname);
        let opts = FuncOpts {
            expand_variadic,
            expand_defaults: true,
            include_out_arguments,
            missing_ok: false,
        };
        let (raw, f) = self.cat.func_candidates_named(
            self.sp,
            &names,
            Some(argtypes.len()),
            argnames,
            opts,
        )?;
        *flags = f;
        let mut best = raw.iter().find(|c| c.args == argtypes).cloned();
        if best.is_none() {
            if argtypes.len() == 1
                && argnames.is_empty()
                && let Some(target) = self.func_name_as_type(&names)
            {
                let source = argtypes[0];
                let iscoercion = if source == UNKNOWN && matches!(fargs[0], Expr::Const(_)) {
                    true
                } else {
                    use super::coerce::Path;
                    match self.find_coercion_pathway(target, source, CoercionContext::Explicit) {
                        Path::Relabel => true,
                        Path::ViaIO => {
                            !((source == catalog::pseudo::RECORD || self.is_complex(source))
                                && self.type_category(target) == TYPCATEGORY_STRING)
                        }
                        _ => false,
                    }
                };
                if iscoercion {
                    return Ok(FuncDetail::Coercion(target));
                }
            }
            if !raw.is_empty() {
                let cur = self.func_match_argtypes(argtypes, raw);
                match cur.len() {
                    0 => {}
                    1 => best = cur.into_iter().next(),
                    _ => match self.func_select_candidate(argtypes, cur) {
                        Some(c) => best = Some(c),
                        None => return Ok(FuncDetail::Multiple),
                    },
                }
            }
        }
        let Some(best) = best else {
            return Ok(FuncDetail::NotFound);
        };
        if best.oid == 0 {
            return Ok(FuncDetail::Multiple);
        }
        // VARIADIC with named arguments only on the variadic parameter.
        let n = argtypes.len();
        if !argnames.is_empty()
            && !expand_variadic
            && n > 0
            && best.argnumbers.as_ref().is_some_and(|a| a[n - 1] != n - 1)
        {
            *flags |= fgc::VARIADIC_FAIL;
            return Ok(FuncDetail::NotFound);
        }
        let p = self.cat.proc(best.oid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", best.oid
            )
        })?;
        Ok(FuncDetail::Found {
            kind: p.prokind,
            funcid: p.oid,
            rettype: p.prorettype,
            retset: p.proretset,
            nvargs: best.nvargs,
            ndargs: best.ndargs,
            vatype: p.provariadic,
            true_typeids: best.args,
            argnumbers: best.argnumbers,
        })
    }

    /// `ParseFuncOrColumn` for function-call syntax (`fargs` analyzed). An
    /// aggregate comes back as an `Aggref` with its arguments in `args` and
    /// nothing else of `transformAggregateCall` done.
    pub fn parse_func(&self, fc: &ast::FuncCall, fargs: Vec<Expr>) -> Result<Expr> {
        self.parse_func_or_proc(fc, fargs, false)
    }

    /// [`parse_func`](Self::parse_func) for CALL's procedure call.
    pub(crate) fn parse_proc_call(&self, fc: &ast::FuncCall, fargs: Vec<Expr>) -> Result<Expr> {
        self.parse_func_or_proc(fc, fargs, true)
    }

    fn parse_func_or_proc(
        &self,
        fc: &ast::FuncCall,
        fargs: Vec<Expr>,
        proc_call: bool,
    ) -> Result<Expr> {
        // ParseFuncOrColumn: name(composite) is column notation when no
        // function (or no single one) takes it and the composite has that
        // column.
        let could_be_projection = fargs.len() == 1
            && !proc_call
            && fc.funcname.len() == 1
            && fc.agg_order.is_empty()
            && fc.agg_filter.is_none()
            && !fc.agg_star
            && !fc.agg_distinct
            && fc.over.is_none()
            && !fc.func_variadic
            && !matches!(fargs[0], Expr::NamedArg(_))
            && (fargs[0].typ() == catalog::pseudo::RECORD || self.is_complex(fargs[0].typ()));
        let first = could_be_projection.then(|| fargs[0].clone());
        match self.parse_func_call(fc, fargs, proc_call) {
            Err(e)
                if (e.code == sqlstate::UNDEFINED_FUNCTION
                    || e.code == sqlstate::AMBIGUOUS_FUNCTION)
                    && let Some(arg) = first =>
            {
                super::ParseState::new(self)
                    .field_select_ext(arg, &fc.funcname[0], fc.location, false)
                    .or(Err(e))
            }
            r => r,
        }
    }

    fn parse_func_call(
        &self,
        fc: &ast::FuncCall,
        mut fargs: Vec<Expr>,
        proc_call: bool,
    ) -> Result<Expr> {
        let location = fc.location;
        let funcname = &fc.funcname;
        let pos = |e: PgError| self.pos(e, location);
        let actual: Vec<Oid> = fargs.iter().map(Expr::typ).collect();
        // Named arguments must come last and be distinct.
        let mut argnames: Vec<&str> = Vec::new();
        for a in &fargs {
            if let Expr::NamedArg(na) = a {
                if argnames.contains(&na.name.as_str()) {
                    return Err(self.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "argument name \"%s\" used more than once", &na.name
                        ),
                        na.location.0,
                    ));
                }
                argnames.push(&na.name);
            } else if !argnames.is_empty() {
                return Err(self.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "positional argument cannot follow named argument"
                    ),
                    a.location(),
                ));
            }
        }
        let argnames: Vec<String> = argnames.into_iter().map(str::to_owned).collect();
        let argnames: Vec<&str> = argnames.iter().map(String::as_str).collect();
        let mut flags = 0;
        let detail = self
            .func_get_detail(
                funcname,
                &fargs,
                &argnames,
                &actual,
                !fc.func_variadic,
                proc_call,
                &mut flags,
            )
            .map_err(pos)?;
        let sig = || self.func_signature(funcname, &actual, &argnames);
        let nl = || name_list(funcname);
        if proc_call {
            match detail {
                FuncDetail::Found { kind: b'p', .. } => {}
                FuncDetail::Found { .. } | FuncDetail::Coercion(_) => {
                    return Err(pos(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "%s is not a procedure",
                        sig()
                    )
                    .hint("To call a function, use SELECT.", vec![])));
                }
                FuncDetail::Multiple => {
                    return Err(pos(error!(
                        sqlstate::AMBIGUOUS_FUNCTION,
                        "procedure %s is not unique",
                        sig()
                    )
                    .detail("Could not choose a best candidate procedure.", vec![])
                    .hint("You might need to add explicit type casts.", vec![])));
                }
                FuncDetail::NotFound => {
                    let e = error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "procedure %s does not exist",
                        sig()
                    );
                    return Err(pos(proc_lookup_failure_details(e, flags)));
                }
            }
        }
        if let FuncDetail::Found { kind: b'p', .. } = detail
            && !proc_call
        {
            return Err(pos(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "%s is a procedure",
                sig()
            )
            .hint("To call a procedure, use CALL.", vec![])));
        }
        let plain = matches!(
            detail,
            FuncDetail::Found {
                kind: b'f' | b'p',
                ..
            } | FuncDetail::Coercion(_)
        );
        if plain {
            if fc.agg_star {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "%s(*) specified, but %s is not an aggregate function",
                    nl(),
                    nl()
                )));
            }
            if fc.agg_distinct {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "DISTINCT specified, but %s is not an aggregate function",
                    nl()
                )));
            }
            if fc.agg_within_group {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "WITHIN GROUP specified, but %s is not an aggregate function",
                    nl()
                )));
            }
            if !fc.agg_order.is_empty() {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "ORDER BY specified, but %s is not an aggregate function",
                    nl()
                )));
            }
            if fc.agg_filter.is_some() {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "FILTER specified, but %s is not an aggregate function",
                    nl()
                )));
            }
            if fc.over.is_some() {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "OVER specified, but %s is not a window function nor an aggregate function",
                    nl()
                )));
            }
            if fc.ignore_nulls != 0 {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "%s specified, but %s is not a window function",
                    "RESPECT/IGNORE NULLS",
                    nl()
                )));
            }
        }
        let (kind, funcid, rettype, retset, nvargs, ndargs, vatype, mut declared, argnumbers) =
            match detail {
                FuncDetail::Coercion(target) => {
                    let a = fargs.pop().unwrap();
                    return self.coerce_type(
                        a,
                        actual[0],
                        target,
                        -1,
                        CoercionContext::Explicit,
                        CoercionForm::ExplicitCall,
                        location,
                    );
                }
                FuncDetail::Multiple => {
                    return Err(pos(error!(
                        sqlstate::AMBIGUOUS_FUNCTION,
                        "function %s is not unique",
                        sig()
                    )
                    .detail("Could not choose a best candidate function.", vec![])
                    .hint("You might need to add explicit type casts.", vec![])));
                }
                FuncDetail::NotFound => {
                    if fc.agg_order.len() > 1 {
                        return Err(pos(error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "function %s does not exist",
                        sig()
                    )
                    .detail(
                        "No aggregate function matches the given name and argument types.",
                        vec![],
                    )
                    .hint(
                        "Perhaps you misplaced ORDER BY; ORDER BY must appear after all regular arguments of the aggregate.",
                        vec![],
                    )));
                    }
                    let e = error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "function %s does not exist",
                        sig()
                    );
                    return Err(pos(func_lookup_failure_details(
                        e,
                        flags,
                        !argnames.is_empty(),
                    )));
                }
                FuncDetail::Found { kind: b'w', .. }
                    if fc.over.is_none() || fc.agg_within_group =>
                {
                    if fc.over.is_none() {
                        return Err(pos(error!(
                            sqlstate::WRONG_OBJECT_TYPE,
                            "window function %s requires an OVER clause",
                            nl()
                        )));
                    }
                    if fc.agg_within_group {
                        return Err(pos(error!(
                            sqlstate::WRONG_OBJECT_TYPE,
                            "window function %s cannot have WITHIN GROUP",
                            nl()
                        )));
                    }
                    unreachable!()
                }
                FuncDetail::Found {
                    kind,
                    funcid,
                    rettype,
                    retset,
                    nvargs,
                    ndargs,
                    vatype,
                    true_typeids,
                    argnumbers,
                } => (
                    kind,
                    funcid,
                    rettype,
                    retset,
                    nvargs,
                    ndargs,
                    vatype,
                    true_typeids,
                    argnumbers,
                ),
            };
        // func_get_detail tells each named argument its parameter.
        if let Some(an) = &argnumbers {
            for (a, &n) in fargs.iter_mut().zip(an) {
                if let Expr::NamedArg(na) = a {
                    na.argnumber = n as i32;
                }
            }
        }
        let mut aggkind = 0;
        let mut hyp_actual = None;
        if kind == b'a' {
            let a = self.cat.aggregate(funcid).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for aggregate %u", funcid
                )
            })?;
            aggkind = a.aggkind;
            if aggkind != b'n' {
                if !fc.agg_within_group {
                    return Err(pos(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "WITHIN GROUP is required for ordered-set aggregate %s",
                        nl()
                    )));
                }
                if fc.over.is_some() {
                    return Err(pos(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "OVER is not supported for ordered-set aggregate %s",
                        nl()
                    )));
                }
                // The lookup didn't know which arguments are direct ones.
                let naggregated = fc.agg_order.len();
                let ndirect = fargs.len() - naggregated;
                let cat_direct = a.aggnumdirectargs as usize;
                let wrong = |e: PgError| {
                    pos(error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "function %s does not exist",
                        sig()
                    ))
                    .hint(e.message.id, e.message.clone().args)
                };
                let pronargs = if nvargs > 1 {
                    fargs.len() - (nvargs - 1)
                } else {
                    fargs.len()
                };
                let requires = |n: usize, got: usize| {
                    if n == 1 {
                        error!(
                            sqlstate::UNDEFINED_FUNCTION,
                            "There is an ordered-set aggregate %s, but it requires %d direct argument, not %d.",
                            nl(),
                            n as i32,
                            got as i32
                        )
                    } else {
                        error!(
                            sqlstate::UNDEFINED_FUNCTION,
                            "There is an ordered-set aggregate %s, but it requires %d direct arguments, not %d.",
                            nl(),
                            n as i32,
                            got as i32
                        )
                    }
                };
                if vatype == 0 || cat_direct < pronargs {
                    if ndirect != cat_direct {
                        return Err(wrong(requires(cat_direct, ndirect)));
                    }
                } else if aggkind == b'h' {
                    if nvargs != 2 * naggregated {
                        return Err(wrong(error!(
                            sqlstate::UNDEFINED_FUNCTION,
                            "To use the hypothetical-set aggregate %s, the number of hypothetical direct arguments (here %d) must match the number of ordering columns (here %d).",
                            nl(),
                            (nvargs - naggregated) as i32,
                            naggregated as i32
                        )));
                    }
                } else if nvargs <= naggregated {
                    return Err(wrong(if cat_direct == 1 {
                        error!(
                            sqlstate::UNDEFINED_FUNCTION,
                            "There is an ordered-set aggregate %s, but it requires at least %d direct argument.",
                            nl(),
                            cat_direct as i32
                        )
                    } else {
                        error!(
                            sqlstate::UNDEFINED_FUNCTION,
                            "There is an ordered-set aggregate %s, but it requires at least %d direct arguments.",
                            nl(),
                            cat_direct as i32
                        )
                    }));
                }
                if aggkind == b'h' {
                    hyp_actual =
                        Some(self.unify_hypothetical_args(&mut fargs, &declared, naggregated)?);
                }
            } else if fc.agg_within_group {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "%s is not an ordered-set aggregate, so it cannot have WITHIN GROUP",
                    nl()
                )));
            }
            if fc.ignore_nulls != 0 {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "aggregate functions do not accept RESPECT/IGNORE NULLS"
                )));
            }
        }
        // The defaults' types count for polymorphism; the defaults
        // themselves are added at execution (expand_function_arguments).
        let mut actual = hyp_actual.unwrap_or(actual);
        if ndargs > 0 {
            let n = fargs.len();
            let mut params: Vec<usize> = match &argnumbers {
                Some(a) => a[n..].to_vec(),
                None => (n..n + ndargs).collect(),
            };
            // A CALL numbers OUT parameters too; defaults count inputs.
            if proc_call
                && let Some(modes) = self.cat.proc(funcid).and_then(|p| p.proargmodes.as_ref())
            {
                for i in &mut params {
                    *i = modes[..(*i).min(modes.len())]
                        .iter()
                        .filter(|&&m| m != b'o')
                        .count();
                }
            }
            let defaults = crate::exec::expr::function_defaults(self.cat, funcid, params)?;
            actual.extend(defaults.iter().map(Expr::typ));
        }
        // Its errors have no position in stock.
        let rettype = self.enforce_generic_type_consistency(&actual, &mut declared, rettype)?;
        self.check_internal(&declared, rettype, location)?;
        self.make_fn_arguments(&mut fargs, &actual, &declared)?;
        // A function that isn't variadic forgets a VARIADIC decoration.
        let mut func_variadic = fc.func_variadic && vatype != 0;
        if nvargs > 0 && vatype != ANY {
            func_variadic = true;
            let elements = fargs.split_off(fargs.len() - nvargs);
            let loc = elements[0].location();
            // all were coerced to the same type (a polymorphic one resolved)
            let elem = elements[0].typ();
            let a = self.array_type(elem);
            if a == 0 {
                return Err(pos(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not find array type for data type %s",
                    self.format_type(elem)
                )));
            }
            fargs.push(Expr::Array(ArrayExpr {
                array_typeid: a,
                array_collid: 0,
                element_typeid: elem,
                elements,
                multidims: false,
                location: Loc(loc),
                list_start: Loc(-1),
                list_end: Loc(-1),
            }));
        }
        if vatype == ANY
            && func_variadic
            && let Some(last) = actual.get(fargs.len().wrapping_sub(1))
            && self.cx_base_element_type(*last) == 0
        {
            return Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "VARIADIC argument must be an array"
                ),
                fargs.last().unwrap().location(),
            ));
        }
        if kind == b'w' || (kind == b'a' && fc.over.is_some()) {
            let winagg = kind == b'a';
            if fc.agg_distinct {
                return Err(pos(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "DISTINCT is not implemented for window functions"
                )));
            }
            if winagg && fargs.is_empty() && !fc.agg_star {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "%s(*) must be used to call a parameterless aggregate function",
                    nl()
                )));
            }
            if !fc.agg_order.is_empty() {
                return Err(pos(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "aggregate ORDER BY is not implemented for window functions"
                )));
            }
            if !winagg && fc.agg_filter.is_some() {
                return Err(pos(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "FILTER is not implemented for non-aggregate window functions"
                )));
            }
            // The SRF and placement checks are transformWindowFuncCall's
            // (analyze::agg), which knows the parse state.
            return Ok(Expr::WindowFunc(Box::new(WindowFunc {
                winfnoid: funcid,
                wintype: rettype,
                wincollid: 0,
                inputcollid: 0,
                args: fargs,
                aggfilter: None,
                winref: 0,
                winstar: fc.agg_star,
                winagg,
                ignore_nulls: fc.ignore_nulls,
                location: Loc(location),
            })));
        }
        if kind == b'a' {
            if fargs.is_empty() && !fc.agg_star && !fc.agg_within_group {
                return Err(pos(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "%s(*) must be used to call a parameterless aggregate function",
                    nl()
                )));
            }
            if retset {
                return Err(pos(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "aggregates cannot return sets"
                )));
            }
            if !argnames.is_empty() {
                return Err(pos(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "aggregates cannot use named arguments"
                )));
            }
            let args = fargs
                .into_iter()
                .enumerate()
                .map(|(i, expr)| TargetEntry {
                    expr,
                    resno: i as i16 + 1,
                    resname: None,
                    ressortgroupref: 0,
                    resorigtbl: 0,
                    resorigcol: 0,
                    resjunk: false,
                })
                .collect();
            return Ok(Expr::Aggref(Box::new(Aggref {
                aggfnoid: funcid,
                aggdirectargs: Vec::new(),
                aggtype: rettype,
                aggcollid: 0,
                inputcollid: 0,
                aggargtypes: Vec::new(),
                args,
                aggorder: Vec::new(),
                aggdistinct: Vec::new(),
                aggfilter: None,
                aggstar: fc.agg_star,
                aggvariadic: func_variadic,
                aggkind,
                aggpresorted: false,
                agglevelsup: 0,
                location: Loc(location),
            })));
        }
        Ok(Expr::Func(FuncExpr {
            syn: Default::default(),
            funcid,
            funcresulttype: rettype,
            funcretset: retset,
            funcvariadic: func_variadic,
            funcformat: fc.funcformat,
            funccollid: 0,
            inputcollid: 0,
            args: fargs,
            location: Loc(location),
        }))
    }
}

/// `oper_lookup_failure_details`.
fn oper_lookup_failure_details(e: PgError, flags: u32, unary: bool) -> PgError {
    if flags & fgc::NAME_VISIBLE == 0 {
        if flags & fgc::SCHEMA_GIVEN != 0 {
            e
        } else if flags & fgc::NAME_EXISTS == 0 {
            e.detail("There is no operator of that name.", vec![])
        } else {
            e.detail(
                "An operator of that name exists, but it is not in the search_path.",
                vec![],
            )
        }
    } else if unary {
        e.detail(
            "No operator of that name accepts the given argument type.",
            vec![],
        )
        .hint("You might need to add an explicit type cast.", vec![])
    } else {
        e.detail(
            "No operator of that name accepts the given argument types.",
            vec![],
        )
        .hint("You might need to add explicit type casts.", vec![])
    }
}

/// `func_lookup_failure_details` for CALL (the common cases).
fn proc_lookup_failure_details(e: PgError, flags: u32) -> PgError {
    if flags & fgc::NAME_VISIBLE == 0 {
        if flags & fgc::SCHEMA_GIVEN != 0 {
            e
        } else if flags & fgc::NAME_EXISTS == 0 {
            e.detail("There is no procedure of that name.", vec![])
        } else {
            e.detail(
                "A procedure of that name exists, but it is not in the search_path.",
                vec![],
            )
        }
    } else if flags & fgc::ARGCOUNT_MATCH == 0 {
        e.detail(
            "No procedure of that name accepts the given number of arguments.",
            vec![],
        )
    } else {
        e.detail(
            "No procedure of that name accepts the given argument types.",
            vec![],
        )
        .hint("You might need to add explicit type casts.", vec![])
    }
}

/// `func_lookup_failure_details` (not for CALL).
fn func_lookup_failure_details(e: PgError, flags: u32, named: bool) -> PgError {
    if flags & fgc::NAME_VISIBLE == 0 {
        if flags & fgc::SCHEMA_GIVEN != 0 {
            e
        } else if flags & fgc::NAME_EXISTS == 0 {
            e.detail("There is no function of that name.", vec![])
        } else {
            e.detail(
                "A function of that name exists, but it is not in the search_path.",
                vec![],
            )
        }
    } else if flags & fgc::ARGCOUNT_MATCH == 0 {
        e.detail(
            "No function of that name accepts the given number of arguments.",
            vec![],
        )
    } else if named && flags & fgc::ARGNAMES_MATCH == 0 {
        e.detail(
            "No function of that name accepts the given argument names.",
            vec![],
        )
    } else if named && flags & fgc::ARGNAMES_NONDUP == 0 {
        e.detail(
            "In the closest available match, an argument was specified both positionally and by name.",
            vec![],
        )
    } else if named && flags & fgc::ARGNAMES_ALL == 0 {
        e.detail(
            "In the closest available match, not all required arguments were supplied.",
            vec![],
        )
    } else if named && flags & fgc::ARGNAMES_VALID == 0 {
        e.hint(
            "This call would be correct if the variadic array were labeled VARIADIC and placed last.",
            vec![],
        )
    } else if flags & fgc::VARIADIC_FAIL != 0 {
        e.hint(
            "The VARIADIC parameter must be placed last, even when using argument names.",
            vec![],
        )
    } else {
        e.detail(
            "No function of that name accepts the given argument types.",
            vec![],
        )
        .hint("You might need to add explicit type casts.", args![])
    }
}
