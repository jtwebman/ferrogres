//! UPDATE, DELETE and RETURNING: src/backend/parser/analyze.c
//! (`transformUpdateStmt`, `transformDeleteStmt`, `transformReturningClause`,
//! `transformUpdateTargetList`), parse_target.c `transformAssignedExpr`, and
//! the bits of rewriteHandler.c that apply (`process_matched_tle`, defaults).
//!
//! The target relation's row is carried whole to the ModifyTable node: the
//! target list has one entry per attribute (SET expression, or the old
//! column, NULL for dropped ones) and then the `ctid` junk column.
//!
//! Not here: SET with subscripts/fields, `SET (a, b) = ...`, RETURNING
//! `old.`/`new.` and columns of other FROM items, identity and generated
//! columns, domain defaults.

use super::coerce::CoercionContext;
use super::{NsItem, ParseState, empty_query, not_supported, null_const, var};
use crate::exec::typeio::oid::{REFCURSOR, TID, UNKNOWN};
use crate::nodes::*;
use catalog::PgAttribute;
use errors::{Result, error, sqlstate};
use parser::ast::{self, CoercionForm, Node};
use storage::Oid;

impl super::Cx<'_> {
    /// `build_column_default` (rewriteHandler.c): column `a`'s default,
    /// coerced to its type, or `None` if it has none.
    pub(crate) fn column_default(&self, a: &PgAttribute) -> Result<Option<Expr>> {
        // a generated column has no default (its expression is the
        // generation expression)
        if a.attgenerated != 0 {
            return Ok(None);
        }
        if a.attidentity != 0 {
            return super::identity::next_value(self.cat, a).map(Some);
        }
        // no per-column default: the type's (a domain's)
        let adbin = match (a.atthasdef, self.cat.attrdef(a.attrelid, a.attnum)) {
            (true, Some(d)) => Some(d.adbin.clone()),
            _ => self
                .cat
                .typ(a.atttypid)
                .and_then(|t| t.typdefaultbin.clone()),
        };
        let e = match adbin {
            Some(adbin) => crate::nodes::read::string_to_node(&adbin)?,
            // a base type's DEFAULT (typdefault text): an unknown literal
            None => match self.cat.typ(a.atttypid).and_then(|t| t.typdefault.as_ref()) {
                Some(s) => Expr::Const(Const {
                    consttype: UNKNOWN,
                    consttypmod: -1,
                    constcollid: 0,
                    constlen: -2,
                    value: Some(types::Datum::from_bytes(s.as_bytes())),
                    location: Loc(-1),
                }),
                None => return Ok(None),
            },
        };
        let t = e.typ();
        match self.coerce_to_target_type(
            e,
            t,
            a.atttypid,
            a.atttypmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(e) => Ok(Some(e)),
            None => Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" is of type %s but default expression is of type %s",
                &a.attname,
                self.format_type(a.atttypid),
                self.format_type(t)
            )
            .hint("You will need to rewrite or cast the expression.", vec![])),
        }
    }
}

impl super::Cx<'_> {
    /// The DEFAULT keyword written for column `a`: its default, or for a
    /// generated column a marker (a `NextValue` of no sequence) that
    /// `identity::apply_insert` and UPDATE's check recognise.
    pub(crate) fn default_keyword(&self, a: &PgAttribute) -> Result<Option<Expr>> {
        if a.attgenerated != 0 {
            return Ok(Some(Expr::NextValue(NextValueExpr {
                seqid: 0,
                type_id: a.atttypid,
            })));
        }
        let d = self.column_default_or_domain_null(a)?;
        // a view column with no default: the base column's applies
        if d.is_none() && self.cat.rel(a.attrelid).is_some_and(|r| r.relkind == b'v') {
            return Ok(Some(Expr::NextValue(NextValueExpr {
                seqid: 0,
                type_id: a.atttypid,
            })));
        }
        Ok(d)
    }

    /// `column_default`, or for a domain column with none the NULL the
    /// planner's `expand_insert_targetlist` checks against the domain.
    pub(crate) fn column_default_or_domain_null(&self, a: &PgAttribute) -> Result<Option<Expr>> {
        if a.attgenerated != 0 {
            return Ok(None);
        }
        if let Some(e) = self.column_default(a)? {
            return Ok(Some(e));
        }
        let base = self.cat.base_type(a.atttypid);
        if base == a.atttypid {
            return Ok(None);
        }
        Ok(Some(self.coerce_to_domain(
            null_const(base),
            base,
            -1,
            a.atttypid,
            CoercionContext::Implicit,
            CoercionForm::ImplicitCast,
            -1,
            false,
        )))
    }
}

impl ParseState<'_> {
    /// A transition table is found before any relation of the name, and
    /// can't be modified.
    // matches src/backend/parser/parse_clause.c setTargetTable
    pub(crate) fn check_not_enr_target(&self, rv: &ast::RangeVar) -> Result<()> {
        if rv.schemaname.is_none() && self.cx.params.and_then(|p| p.enr(&rv.relname)).is_some() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "relation \"%s\" cannot be the target of a modifying statement", &rv.relname
            ));
        }
        Ok(())
    }

    /// `setTargetTable` (with `alsoSource`): the target is the first range
    /// table entry, in the join tree and visible to name lookup.
    fn set_target_table(&mut self, rv: &ast::RangeVar) -> Result<NsItem> {
        self.check_not_enr_target(rv)?;
        let ns = self.add_relation(rv)?;
        self.joinlist.push(JoinNode::Rel(ns.rtindex));
        self.namespace.push(ns.clone());
        Ok(ns)
    }

    /// UPDATE's FROM / DELETE's USING: the target is visible there only to
    /// LATERAL items, which may not reference it either (it yields an
    /// error rather than a silent outer reference).
    // matches src/backend/parser/analyze.c transformUpdateStmt
    fn transform_from_clause_beside_target(
        &mut self,
        rti: usize,
        from: &[ast::TableRef],
    ) -> Result<()> {
        self.target_rti = Some(rti);
        let set = |ps: &mut Self, lateral_only: bool| {
            for n in ps.namespace.iter_mut().filter(|n| n.rtindex == rti) {
                n.lateral_only = lateral_only;
                n.lateral_ok = !lateral_only;
            }
        };
        set(self, true);
        let r = self.transform_from_clause(from);
        set(self, false);
        r
    }

    /// `transformAssignedExpr`'s coercion to the column type.
    pub(crate) fn transform_assigned_expr(
        &self,
        e: Expr,
        name: &str,
        a: &PgAttribute,
    ) -> Result<Expr> {
        let t = e.typ();
        let loc = e.location();
        match self.cx.coerce_to_target_type(
            e,
            t,
            a.atttypid,
            a.atttypmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(e) => Ok(e),
            None => Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "column \"%s\" is of type %s but expression is of type %s",
                    name,
                    self.cx.format_type(a.atttypid),
                    self.cx.format_type(t)
                )
                .hint("You will need to rewrite or cast the expression.", vec![]),
                loc,
            )),
        }
    }

    /// `transformAssignedExpr` with indirection: `e` assigned to the
    /// element or slice of column `a` (old value `base`: the column's Var
    /// for UPDATE, a NULL for INSERT) named by `ind`
    /// (`transformAssignmentIndirection`, subscripts only).
    pub(crate) fn transform_assigned_target(
        &mut self,
        e: Expr,
        name: &str,
        a: &PgAttribute,
        ind: &[ast::IndirectionEl],
        base: Expr,
        location: i32,
    ) -> Result<Expr> {
        if ind.is_empty() {
            return self.transform_assigned_expr(e, name, a);
        }
        let t = (a.atttypid, a.atttypmod, a.attcollation);
        self.assignment_indirection(Some(base), name, false, t, ind, e, location)
    }

    /// `transformAssignmentIndirection` (parse_target.c): `rhs` assigned
    /// through `ind` into a value of type `t` (type, typmod, collation)
    /// whose old value is `base` (inner levels: a CaseTest).
    #[allow(clippy::too_many_arguments)]
    fn assignment_indirection(
        &mut self,
        base: Option<Expr>,
        name: &str,
        subscripting: bool,
        t: (Oid, i32, Oid),
        ind: &[ast::IndirectionEl],
        rhs: Expr,
        location: i32,
    ) -> Result<Expr> {
        let (typ, typmod, _) = t;
        let mut base = base.unwrap_or(Expr::CaseTest(CaseTestExpr {
            type_id: t.0,
            type_mod: t.1,
            collation: t.2,
        }));
        let mut subs = Vec::new();
        for (i, el) in ind.iter().enumerate() {
            let field = match el {
                ast::IndirectionEl::AIndices(x) => {
                    subs.push(&**x);
                    continue;
                }
                ast::IndirectionEl::AStar => {
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "row expansion via \"*\" is not supported here"
                        ),
                        location,
                    ));
                }
                ast::IndirectionEl::String(f) => f,
            };
            if !subs.is_empty() {
                return self.assignment_subscripts(base, name, t, &subs, &ind[i..], rhs, location);
            }
            let cat = self.cx.cat;
            let (btyp, bmod) = cat.base_type_and_typmod(typ, typmod);
            let relid = cat.typ(btyp).map_or(0, |t| t.typrelid);
            if relid == 0 {
                return Err(self.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "cannot assign to field \"%s\" of column \"%s\" because its type %s is not a composite type",
                        field.as_str(),
                        name,
                        self.cx.format_type(typ)
                    ),
                    location,
                ));
            }
            let Some(fa) =
                (cat.columns(relid).iter()).find(|c| !c.attisdropped && c.attname == *field)
            else {
                return Err(self.pos(
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "cannot assign to field \"%s\" of column \"%s\" because there is no such column in data type %s",
                        field.as_str(),
                        name,
                        self.cx.format_type(typ)
                    ),
                    location,
                ));
            };
            let ft = (fa.atttypid, fa.atttypmod, fa.attcollation);
            let attnum = fa.attnum;
            let rhs =
                self.assignment_indirection(None, field, false, ft, &ind[i + 1..], rhs, location)?;
            let fs = Expr::FieldStore(Box::new(FieldStore {
                arg: std::mem::replace(&mut base, null_const(UNKNOWN)),
                newvals: vec![rhs],
                fieldnums: vec![attnum],
                resulttype: btyp,
            }));
            if btyp == typ {
                return Ok(fs);
            }
            return Ok(self.cx.coerce_to_domain(
                fs,
                btyp,
                bmod,
                typ,
                CoercionContext::Implicit,
                CoercionForm::ImplicitCast,
                location,
                false,
            ));
        }
        if !subs.is_empty() {
            return self.assignment_subscripts(base, name, t, &subs, &[], rhs, location);
        }
        let rt = rhs.typ();
        match self.cx.coerce_to_target_type(
            rhs,
            rt,
            typ,
            typmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(r) => Ok(r),
            None => {
                let e = if subscripting {
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "subscripted assignment to \"%s\" requires type %s but expression is of type %s",
                        name,
                        self.cx.format_type(typ),
                        self.cx.format_type(rt)
                    )
                } else {
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "subfield \"%s\" is of type %s but expression is of type %s",
                        name,
                        self.cx.format_type(typ),
                        self.cx.format_type(rt)
                    )
                };
                Err(self.pos(
                    e.hint("You will need to rewrite or cast the expression.", vec![]),
                    location,
                ))
            }
        }
    }

    /// `transformAssignmentSubscripts`.
    #[allow(clippy::too_many_arguments)]
    fn assignment_subscripts(
        &mut self,
        base: Expr,
        name: &str,
        t: (Oid, i32, Oid),
        subs: &[&ast::AIndices],
        rest: &[ast::IndirectionEl],
        rhs: Expr,
        location: i32,
    ) -> Result<Expr> {
        let (target, typmod, coll) = t;
        // transformContainerType
        let (b, cmod) = self.cx.cat.base_type_and_typmod(target, typmod);
        let container = match b {
            crate::exec::typeio::oid::INT2VECTOR => 1005,
            crate::exec::typeio::oid::OIDVECTOR => 1028,
            t => t,
        };
        let mut sbs = self.transform_container_subscripts(base, container, cmod, subs, true)?;
        let ccoll = if container == target {
            coll
        } else {
            self.cx.cat.typ(container).map_or(0, |t| t.typcollation)
        };
        let need = (sbs.refrestype, sbs.reftypmod, ccoll);
        let rhs = self.assignment_indirection(None, name, true, need, rest, rhs, location)?;
        sbs.refassgnexpr = Some(rhs);
        sbs.refrestype = container;
        sbs.reftypmod = cmod;
        let r = Expr::SubscriptingRef(Box::new(sbs));
        if container == target {
            return Ok(r);
        }
        match self.cx.coerce_to_target_type(
            r,
            container,
            target,
            typmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(r) => Ok(r),
            None => Err(self.pos(
                error!(
                    sqlstate::CANNOT_COERCE,
                    "cannot cast type %s to %s",
                    self.cx.format_type(container),
                    self.cx.format_type(target)
                ),
                location,
            )),
        }
    }
    /// `transformReturningClause`: RETURNING over the namespace items
    /// visible to it, reading the target `rti`; sets `q`'s OLD/NEW aliases.
    pub(crate) fn transform_returning(
        &mut self,
        q: &mut Query,
        rc: Option<&ast::ReturningClause>,
        rti: usize,
    ) -> Result<Vec<TargetEntry>> {
        self.transform_returning_kind(q, rc, rti, super::ExprKind::Returning)
    }

    /// `addNSItemForReturning`: the OLD or NEW alias of the target.
    fn add_nsitem_for_returning(&mut self, rti: usize, alias: &str, which: ReturningType) {
        let target = (self.namespace.iter())
            .find(|n| n.rtindex == rti && n.returning == ReturningType::Default)
            .expect("RETURNING target in the namespace")
            .clone();
        let mut names = target.names.clone();
        std::rc::Rc::make_mut(&mut names).aliasname = alias.into();
        let mut columns = target.columns;
        for c in std::rc::Rc::make_mut(&mut columns).iter_mut().flatten() {
            if let Expr::Var(v) = c {
                v.varreturningtype = which;
            }
        }
        // a table-only item
        self.namespace.push(super::NsItem {
            rtindex: rti,
            names,
            columns,
            rel_visible: true,
            cols_visible: false,
            lateral_only: false,
            lateral_ok: true,
            returning: which,
            dontexpand: 0,
        });
    }

    /// [`transform_returning`](Self::transform_returning); MERGE's
    /// (`kind` MergeReturning) may read the source's columns too.
    pub(crate) fn transform_returning_kind(
        &mut self,
        q: &mut Query,
        rc: Option<&ast::ReturningClause>,
        rti: usize,
        kind: super::ExprKind,
    ) -> Result<Vec<TargetEntry>> {
        let Some(rc) = rc else {
            return Ok(Vec::new());
        };
        let save_nslen = self.namespace.len();
        for o in &rc.options {
            let (slot, which, what) = match o.option {
                ast::ReturningOptionKind::Old => {
                    (&mut q.returning_old_alias, ReturningType::Old, "OLD")
                }
                ast::ReturningOptionKind::New => {
                    (&mut q.returning_new_alias, ReturningType::New, "NEW")
                }
            };
            if slot.is_some() {
                return Err(self.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "%s cannot be specified multiple times", what
                    ),
                    o.location,
                ));
            }
            *slot = Some(o.value.clone());
            if self.refname_nsitem(None, &o.value, -1)?.is_some() {
                return Err(self.pos(
                    error!(
                        sqlstate::DUPLICATE_ALIAS,
                        "table name \"%s\" specified more than once", &o.value
                    ),
                    o.location,
                ));
            }
            self.add_nsitem_for_returning(rti, &o.value, which);
        }
        // "old"/"new" unless masked by existing relations
        for (name, which) in [("old", ReturningType::Old), ("new", ReturningType::New)] {
            let slot = match which {
                ReturningType::Old => &q.returning_old_alias,
                _ => &q.returning_new_alias,
            };
            if slot.is_none() && self.refname_nsitem(None, name, -1)?.is_none() {
                match which {
                    ReturningType::Old => q.returning_old_alias = Some(name.into()),
                    _ => q.returning_new_alias = Some(name.into()),
                }
                self.add_nsitem_for_returning(rti, name, which);
            }
        }
        let list = self.with_kind(kind, |ps| ps.transform_target_list(&rc.exprs));
        self.namespace.truncate(save_nslen);
        let mut list = list?;
        if list.is_empty() {
            let loc = rc
                .exprs
                .first()
                .and_then(|r| r.val.as_ref())
                .map_or(-1, Node::location);
            return Err(self.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "RETURNING must have at least one column"
                ),
                loc,
            ));
        }
        self.mark_target_list_origins(&mut list);
        self.resolve_target_list_unknowns(&mut list)?;
        Ok(list)
    }
}

/// The UPDATE/DELETE target list the executor runs (`rewriteTargetListIU`
/// and `preprocess_targetlist`): every column, `set`'s new values, then
/// the row's ctid.
pub(crate) fn whole_row(
    rti: usize,
    attrs: &[PgAttribute],
    set: Vec<(i16, Expr)>,
    returning: &[TargetEntry],
) -> Vec<TargetEntry> {
    whole_row_junk(rti, attrs, set, Vec::new(), returning)
}

/// [`whole_row`] with the MULTIEXPR SubLinks of `SET (a, b) = (SELECT ...)`
/// (resjunk entries before the row identity).
pub(crate) fn whole_row_junk(
    rti: usize,
    attrs: &[PgAttribute],
    mut set: Vec<(i16, Expr)>,
    junk: Vec<Expr>,
    returning: &[TargetEntry],
) -> Vec<TargetEntry> {
    // (room for the junk entries too: no regrowth)
    let mut tl: Vec<TargetEntry> = Vec::with_capacity(attrs.len() + junk.len() + 2);
    tl.extend(attrs.iter().map(|a| {
        let expr = if a.attisdropped {
            null_const(UNKNOWN)
        } else if let Some(i) = set.iter().position(|s| s.0 == a.attnum) {
            // (each column is set once: moved, not copied)
            set.swap_remove(i).1
        } else if a.attgenerated == b'v' {
            // a virtual column stores NULL
            null_const(a.atttypid)
        } else {
            var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation)
        };
        TargetEntry {
            expr,
            resno: a.attnum,
            resname: Some(a.attname.clone()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        }
    }));
    for expr in junk {
        tl.push(TargetEntry {
            expr,
            resno: tl.len() as i16 + 1,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
    }
    tl.push(TargetEntry {
        expr: var(rti, -1, TID, -1, 0),
        resno: tl.len() as i16 + 1,
        resname: Some("ctid".into()),
        ressortgroupref: 0,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: true,
    });
    // RETURNING's columns of the other tables, after the row identity
    // (the executor reads them back by [`returning_extras`]).
    for v in returning_extras(rti, returning.iter().map(|t| &t.expr)) {
        tl.push(TargetEntry {
            expr: Expr::Var(v),
            resno: tl.len() as i16 + 1,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
    }
    tl
}

/// An UPDATE/DELETE of a foreign table with row triggers reads the old row
/// whole (`wholerow`, after the FDW's `ctid`: `add_row_identity_columns`).
pub(crate) fn foreign_wholerow(
    cat: &catalog::CatalogSnapshot,
    relid: storage::Oid,
    rti: usize,
    cmd: CmdType,
    tl: &mut Vec<TargetEntry>,
) {
    use parser::ast::{TRIGGER_TYPE_INSTEAD, TRIGGER_TYPE_ROW};
    let ev = crate::trigger::event_of(cmd);
    // (an UPDATE always: the new row's unchanged columns, RETURNING OLD)
    if cat.rel(relid).is_none_or(|r| r.relkind != b'f')
        || cmd != CmdType::Update
            && !cat.triggers(relid).iter().any(|t| {
                t.tgtype & (TRIGGER_TYPE_ROW | TRIGGER_TYPE_INSTEAD | ev) == TRIGGER_TYPE_ROW | ev
            })
    {
        return;
    }
    let Some(at) = tl
        .iter()
        .position(|t| t.resjunk && t.resname.as_deref() == Some("ctid"))
    else {
        return;
    };
    let row = Expr::Row(RowExpr {
        args: (cat.columns(relid).iter())
            .map(|a| match a.attisdropped {
                true => super::null_const(types::typoid::INT4),
                false => var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation),
            })
            .collect(),
        row_typeid: cat.rel(relid).map_or(0, |r| r.reltype),
        row_format: parser::ast::CoercionForm::ImplicitCast,
        colnames: Vec::new(),
        wholerow: Syn(rti, 0, 0),
        location: Loc(-1),
    });
    tl.insert(
        at + 1,
        TargetEntry {
            expr: row,
            resno: 0,
            resname: Some("wholerow".into()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        },
    );
    crate::plan::renumber_junk(tl);
}

/// The Vars RETURNING reads from tables other than the target `rti` (the
/// FROM/USING tables), first use first.
pub(crate) fn returning_extras<'a>(
    rti: usize,
    ret: impl IntoIterator<Item = &'a Expr>,
) -> Vec<Var> {
    let mut out: Vec<Var> = Vec::new();
    for e in ret {
        for v in e.vars() {
            if v.varlevelsup == 0
                && v.varno != rti
                && v.varreturningtype == ReturningType::Default
                && !out
                    .iter()
                    .any(|o| (o.varno, o.varattno) == (v.varno, v.varattno))
            {
                out.push(v.clone());
            }
        }
    }
    out
}

/// An UPDATE's SET entries as written (a rule action's target list).
fn set_entries(attrs: &[PgAttribute], set: Vec<(i16, Expr)>, junk: Vec<Expr>) -> Vec<TargetEntry> {
    let next = attrs.len() as i16 + 1;
    let junk = junk
        .into_iter()
        .zip(next..)
        .map(|(expr, resno)| TargetEntry {
            expr,
            resno,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
    set.into_iter()
        .map(|(attnum, expr)| TargetEntry {
            expr,
            resno: attnum,
            resname: attrs
                .iter()
                .find(|a| a.attnum == attnum)
                .map(|a| a.attname.clone()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        })
        .chain(junk)
        .collect()
}

/// `get_assignment_input` (rewriteHandler.c).
fn assignment_input(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::FieldStore(f) => Some(&f.arg),
        Expr::SubscriptingRef(r) if r.refassgnexpr.is_some() => Some(&r.refexpr),
        _ => None,
    }
}

/// `process_matched_tle`: a later assignment to the same column (`SET
/// a[1] = x, a[2] = y`, `SET c.f = x, c.g = y`) applies on top of the
/// earlier one.
pub(crate) fn merge_assignment(prior: Expr, src: Expr, name: &str) -> Result<Expr> {
    let dup = || {
        error!(
            sqlstate::SYNTAX_ERROR,
            "multiple assignments to same column \"%s\"", name
        )
    };
    // both coerced to the same domain: merge under one coercion
    if let (Expr::CoerceToDomain(s), Expr::CoerceToDomain(p)) = (&src, &prior)
        && s.resulttype == p.resulttype
    {
        let (Expr::CoerceToDomain(mut s), Expr::CoerceToDomain(p)) = (src, prior) else {
            unreachable!()
        };
        s.arg = Box::new(merge_assignment(*p.arg, *s.arg, name)?);
        return Ok(Expr::CoerceToDomain(s));
    }
    let (Some(src_in), Some(mut bottom)) = (assignment_input(&src), assignment_input(&prior))
    else {
        return Err(dup());
    };
    if src.typ() != prior.typ() {
        return Err(dup());
    }
    while let Some(b) = assignment_input(bottom) {
        bottom = b;
    }
    // equal() ignores locations
    let same = match (bottom, src_in) {
        (Expr::Var(a), Expr::Var(b)) => {
            (a.varno, a.varattno, a.varlevelsup) == (b.varno, b.varattno, b.varlevelsup)
        }
        (a, b) => a == b,
    };
    if !same {
        return Err(dup());
    }
    Ok(match (src, prior) {
        (Expr::FieldStore(mut s), Expr::FieldStore(mut p)) => {
            p.newvals.append(&mut s.newvals);
            p.fieldnums.append(&mut s.fieldnums);
            Expr::FieldStore(p)
        }
        (Expr::FieldStore(mut s), prior) => {
            s.arg = prior;
            Expr::FieldStore(s)
        }
        (Expr::SubscriptingRef(mut r), prior) => {
            r.refexpr = prior;
            Expr::SubscriptingRef(r)
        }
        _ => return Err(dup()),
    })
}

/// `rewriteTargetListIU`'s `process_matched_tle` over a target list:
/// later entries for a column merge into its first.
pub(crate) fn merge_matched(tl: &mut Vec<TargetEntry>) -> Result<()> {
    let mut out: Vec<TargetEntry> = Vec::with_capacity(tl.len());
    for t in std::mem::take(tl) {
        match out
            .iter_mut()
            .find(|p| !t.resjunk && !p.resjunk && p.resno == t.resno)
        {
            Some(p) => {
                let prior = std::mem::replace(&mut p.expr, null_const(UNKNOWN));
                p.expr = merge_assignment(prior, t.expr, t.resname.as_deref().unwrap_or(""))?;
            }
            None => out.push(t),
        }
    }
    *tl = out;
    Ok(())
}

/// An UPDATE's new values as (attnum, value).
pub(crate) type SetList = Vec<(i16, Expr)>;

impl ParseState<'_> {
    /// `transformUpdateTargetList`: the new values of `targets` as `(attnum,
    /// value)`; `alias` is the target's name (for the SET hint).
    pub(crate) fn transform_update_set(
        &mut self,
        targets: &[ast::ResTarget],
        rti: usize,
        relname: &str,
        alias: &str,
        attrs: &[PgAttribute],
    ) -> Result<(SetList, Vec<Expr>)> {
        let mut exprs = Vec::new();
        // The MULTIEXPR SubLinks, numbered from 1 (`p_multiassign_exprs`)
        // and the source of the multiassignment being read.
        let mut junk: Vec<Expr> = Vec::new();
        let mut row: Vec<Option<Expr>> = Vec::new();
        for t in targets {
            exprs.push(match t.val.as_ref().expect("SET without a value") {
                Node::SetToDefault(_) => None,
                Node::MultiAssignRef(m) => {
                    self.transform_multi_assign_ref(m, &mut junk, &mut row)?
                }
                n => {
                    Some(self.with_kind(super::ExprKind::UpdateSource, |ps| ps.transform_expr(n))?)
                }
            });
        }
        let mut set: Vec<(i16, Expr)> = Vec::new();
        for (t, e) in targets.iter().zip(exprs) {
            let name = t.name.as_deref().unwrap_or("");
            let att = attrs.iter().find(|a| !a.attisdropped && a.attname == name);
            let sys = ["ctid", "xmin", "cmin", "xmax", "cmax", "tableoid"].contains(&name);
            let Some(a) = att else {
                if sys {
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "cannot assign to system column \"%s\"", name
                        ),
                        t.location,
                    ));
                }
                let mut e = error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column \"%s\" of relation \"%s\" does not exist", name, relname
                );
                if !t.indirection.is_empty() && name == alias {
                    e = e.hint(
                        "SET target columns cannot be qualified with the relation name.",
                        vec![],
                    );
                }
                return Err(self.pos(e, t.location));
            };
            let e = match e {
                Some(e) => e,
                None if !t.indirection.is_empty() => {
                    let msg = if matches!(t.indirection[0], ast::IndirectionEl::AIndices(_)) {
                        "cannot set an array element to DEFAULT"
                    } else {
                        "cannot set a subfield to DEFAULT"
                    };
                    return Err(self.pos(
                        errors::PgError::new(
                            errors::Severity::Error,
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            msg,
                            vec![],
                        ),
                        t.location,
                    ));
                }
                None => self
                    .cx
                    .default_keyword(a)?
                    .unwrap_or_else(|| null_const(UNKNOWN)),
            };
            if a.attgenerated != 0 {
                // only DEFAULT can be assigned; stored columns are
                // recomputed and virtual ones hold NULL
                if matches!(e, Expr::NextValue(_)) {
                    continue;
                }
                return Err(error!(
                    sqlstate::GENERATED_ALWAYS,
                    "column \"%s\" can only be updated to DEFAULT", name
                )
                .detail(
                    "Column \"%s\" is a generated column.",
                    errors::args![name.to_string()],
                ));
            }
            let mut base = var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation);
            if let Expr::Var(v) = &mut base {
                v.location = Loc(t.location);
            }
            super::identity::check_update(a, &e)?;
            let e = self.transform_assigned_target(e, name, a, &t.indirection, base, t.location)?;
            // process_matched_tle (a rule's action is stored as written)
            match set
                .iter()
                .position(|s| s.0 == a.attnum && !self.rule_action)
            {
                Some(i) => {
                    let prior = std::mem::replace(&mut set[i].1, null_const(UNKNOWN));
                    set[i].1 = merge_assignment(prior, e, name)?;
                }
                None => set.push((a.attnum, e)),
            }
        }
        Ok((set, junk))
    }

    /// `transformMultiAssignRef`: column `colno` of `SET (a, b) = source`;
    /// `None` for DEFAULT inside a ROW. `junk` collects the MULTIEXPR
    /// SubLinks, `row` the current ROW source's values.
    fn transform_multi_assign_ref(
        &mut self,
        m: &ast::MultiAssignRef,
        junk: &mut Vec<Expr>,
        row: &mut Vec<Option<Expr>>,
    ) -> Result<Option<Expr>> {
        let mismatch = |ps: &Self, loc: i32| {
            ps.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "number of columns does not match number of values"
                ),
                loc,
            )
        };
        if m.colno == 1 {
            match &m.source {
                Node::SubLink(sl) if sl.sub_link_type == ast::SubLinkType::Expr => {
                    let e = self.with_kind(super::ExprKind::UpdateSource, |ps| {
                        ps.transform_sub_link_as(sl, None, true)
                    })?;
                    let Expr::SubLink(mut s) = e else {
                        unreachable!()
                    };
                    let n = s
                        .subselect
                        .target_list
                        .iter()
                        .filter(|t| !t.resjunk)
                        .count();
                    if n != m.ncolumns as usize {
                        return Err(mismatch(self, s.location.0));
                    }
                    s.sub_link_id = junk.len() + 1;
                    junk.push(Expr::SubLink(s));
                    row.clear();
                }
                Node::RowExpr(r) => {
                    row.clear();
                    for a in &r.args {
                        match a {
                            Node::SetToDefault(_) => row.push(None),
                            Node::ColumnRef(c)
                                if matches!(c.fields.last(), Some(ast::ColumnField::AStar)) =>
                            {
                                row.extend(
                                    self.expand_column_ref_star(c)?
                                        .into_iter()
                                        .map(|x| Some(x.1)),
                                );
                            }
                            a => {
                                let e = self.with_kind(super::ExprKind::UpdateSource, |ps| {
                                    ps.transform_expr(a)
                                })?;
                                row.push(Some(e));
                            }
                        }
                    }
                    if row.len() != m.ncolumns as usize {
                        return Err(mismatch(self, r.location));
                    }
                }
                n => {
                    return Err(self.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "source for a multiple-column UPDATE item must be a sub-SELECT or ROW() expression"
                        ),
                        n.location(),
                    ));
                }
            }
        }
        if matches!(m.source, Node::RowExpr(_)) {
            return Ok(std::mem::take(&mut row[m.colno as usize - 1]));
        }
        let Some(Expr::SubLink(s)) = junk.last() else {
            unreachable!()
        };
        let t = s
            .subselect
            .target_list
            .iter()
            .filter(|t| !t.resjunk)
            .nth(m.colno as usize - 1)
            .expect("multiassign column");
        Ok(Some(Expr::Param(Param {
            paramkind: ParamKind::MultiExpr,
            paramid: (s.sub_link_id << 16) | m.colno as usize,
            paramtype: t.expr.typ(),
            paramtypmod: t.expr.typmod(),
            paramcollid: t.expr.collation(),
            location: Loc(t.expr.location()),
        })))
    }
}

/// `WHERE CURRENT OF cursor` of UPDATE/DELETE on range table entry `rti`
/// (table `relid`): `transformCurrentOfExpr`, after the view check of
/// `transformDeleteStmt`/`transformUpdateStmt`. `None` for another WHERE.
fn current_of(
    cx: &super::Cx,
    w: Option<&Node>,
    rti: usize,
    relid: storage::Oid,
) -> Result<Option<Expr>> {
    let Some(Node::CurrentOfExpr(c)) = w else {
        return Ok(None);
    };
    if cx.cat.rel(relid).is_some_and(|r| r.relkind == b'v') {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "WHERE CURRENT OF on a view is not implemented"
        ));
    }
    // ponytail: `WHERE CURRENT OF $n` (no name) isn't supported yet.
    let Some(name) = &c.cursor_name else {
        return Err(not_supported("WHERE CURRENT OF a cursor parameter"));
    };
    // matches src/backend/parser/parse_expr.c transformCurrentOfExpr: a
    // name the parser hooks turn into a refcursor parameter (PL/pgSQL)
    let mut cursor_param = 0;
    if let Some(h) = cx.params {
        let cref = ast::ColumnRef {
            fields: vec![ast::ColumnField::String(name.clone())],
            location: -1,
        };
        let node = match h.pre_column_ref(cx, &cref)? {
            Some(n) => Some(n),
            None => h.post_column_ref(cx, &cref, None)?,
        };
        if let Some(Expr::Param(p)) = node
            && p.paramkind == ParamKind::Extern
            && p.paramtype == REFCURSOR
        {
            cursor_param = p.paramid;
        }
    }
    Ok(Some(Expr::CurrentOf(Box::new(CurrentOfExpr {
        cursor_name: name.clone(),
        cursor_param,
        relid,
        args: vec![
            var(rti, -1, TID, -1, 0),
            var(rti, -6, types::typoid::OID, -1, 0),
        ],
    }))))
}

/// `transformUpdateStmt`.
pub(crate) fn transform_update_stmt(mut ps: ParseState, stmt: &ast::UpdateStmt) -> Result<Query> {
    let cx = ps.cx;
    let mut q = empty_query(CmdType::Update);
    if let Some(w) = &stmt.with_clause {
        ps.transform_with_clause(w)?;
    }
    let target = ps.set_target_table(&stmt.relation)?;
    let rti = target.rtindex;
    let RteKind::Relation { relid, .. } = ps.rtable[rti - 1].kind else {
        unreachable!()
    };
    ps.transform_from_clause_beside_target(rti, &stmt.from_clause)?;
    let quals = current_of(cx, stmt.where_clause.as_ref(), rti, relid)?;
    let quals = match quals {
        Some(q) => Some(q),
        None => ps.transform_where_clause(stmt.where_clause.as_ref(), "WHERE")?,
    };
    let rc = ps.transform_returning(&mut q, stmt.returning_clause.as_ref(), rti)?;
    q.returning_list = rc;

    // transformUpdateTargetList: the expressions first, then the columns.
    let attrs = cx.cat.columns(relid);
    let relname = cx
        .cat
        .rel(relid)
        .map_or("", |r| r.relname.as_str())
        .to_string();
    let (set, junk) = ps.transform_update_set(
        &stmt.target_list,
        rti,
        &relname,
        &target.names.aliasname,
        attrs,
    )?;
    // the columns set need UPDATE (transformUpdateTargetList's
    // updatedCols; the rest of the target's needs come from aclchk::mark)
    ps.rtable[rti - 1].perm = Some(std::sync::Arc::new(crate::aclchk::RelPerm {
        updated: set.iter().map(|s| s.0).collect(),
        ..Default::default()
    }));
    q.target_list = if ps.rule_action {
        set_entries(attrs, set, junk)
    } else {
        whole_row_junk(rti, attrs, set, junk, &q.returning_list)
    };
    foreign_wholerow(cx.cat, relid, rti, q.command_type, &mut q.target_list);
    q.result_relation = rti;
    q.cte_list = ps.take_cte_list();
    q.lateral = ps.lateral;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals,
    };
    super::collate::try_assign_query_collations(cx, &mut q)?;
    Ok(q)
}

/// `transformDeleteStmt`.
pub(crate) fn transform_delete_stmt(mut ps: ParseState, stmt: &ast::DeleteStmt) -> Result<Query> {
    let cx = ps.cx;
    let mut q = empty_query(CmdType::Delete);
    if let Some(w) = &stmt.with_clause {
        ps.transform_with_clause(w)?;
    }
    let rti = ps.set_target_table(&stmt.relation)?.rtindex;
    let RteKind::Relation { relid, .. } = ps.rtable[rti - 1].kind else {
        unreachable!()
    };
    ps.transform_from_clause_beside_target(rti, &stmt.using_clause)?;
    let quals = current_of(cx, stmt.where_clause.as_ref(), rti, relid)?;
    let quals = match quals {
        Some(q) => Some(q),
        None => ps.transform_where_clause(stmt.where_clause.as_ref(), "WHERE")?,
    };
    let rc = ps.transform_returning(&mut q, stmt.returning_clause.as_ref(), rti)?;
    q.returning_list = rc;
    let attrs = cx.cat.columns(relid);
    if !ps.rule_action {
        q.target_list = whole_row(rti, attrs, Vec::new(), &q.returning_list);
    }
    foreign_wholerow(cx.cat, relid, rti, q.command_type, &mut q.target_list);
    q.result_relation = rti;
    q.cte_list = ps.take_cte_list();
    q.lateral = ps.lateral;
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals,
    };
    super::collate::try_assign_query_collations(cx, &mut q)?;
    Ok(q)
}

/// Replace the MULTIEXPR Params in `e` by the sublink column they read
/// (`junk`: the MULTIEXPR SubLinks in ID order). Stock turns them into the
/// subplan's output Params (setrefs.c); here each column reads the (cached
/// if uncorrelated) subquery result itself.
pub(crate) fn multiexpr_to_sublinks(e: &mut Expr, junk: &[Expr]) {
    if let Expr::Param(p) = e
        && p.paramkind == ParamKind::MultiExpr
        && let Some(Expr::SubLink(s)) = junk.get((p.paramid >> 16) - 1)
    {
        let mut s = s.clone();
        s.out_col = p.paramid & 0xFFFF;
        s.typ = p.paramtype;
        s.typmod = p.paramtypmod;
        s.collid = p.paramcollid;
        *e = Expr::SubLink(s);
        return;
    }
    for c in e.children_mut() {
        multiexpr_to_sublinks(c, junk);
    }
}
