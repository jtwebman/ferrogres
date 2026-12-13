//! The host side of the extension API's foreign-data wrappers
//! ([`ext::fdw`]): [`Routine`]'s methods turn the planner's, executor's
//! and EXPLAIN's calls into the API's entry points, catalog rows and
//! expressions into its views, and views back into expressions
//! ([`unview`]).
//!
//! This planner builds plans before costing them, so the scan's
//! [`ext::fdw::Fdw::get_plan`] comes first (its path `None`, or the
//! sorted path for one of [`Routine::sorted_scan`]'s orders), and
//! [`ext::fdw::Fdw::get_paths`] then costs it. Join pushdown keeps the
//! wrapper's paths ([`RelPrivate`]: the path and the expressions its views
//! came from); upper-relation pushdown starts from the plan below
//! ([`ext::fdw::UpperRel`]).

use super::{
    BaseRel, FinalRel, ForeignModifyState, ForeignPath, ForeignRel, ForeignScanState, GroupPlan,
    GroupRel, JoinRel, ModifyRel, PlanCx, RelPrivate, RelSize, SortSpec,
};
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::funccmds::ExtCx;
use crate::nodes::{CmdType, Expr, ForeignScan};
use crate::plan::cost::{Params, QualCost};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use ext::fdw as api;
use ext::host::{host_result, opt_datums, result};
use std::any::Any;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use storage::Oid;

/// A wrapper's routine (`FdwRoutine`): its handler's [`api::Fdw`].
#[derive(Clone, Copy)]
pub(crate) struct Routine(pub &'static dyn api::Fdw);

fn options(items: Option<&[String]>) -> api::Options {
    api::parse_options(items.unwrap_or_default().iter().map(String::as_str))
}

/// The API's view of server `srv`.
pub(crate) fn server(srv: &catalog::PgForeignServer) -> api::Server {
    api::Server {
        oid: srv.oid,
        name: srv.srvname.clone(),
        server_type: srv.srvtype.clone(),
        version: srv.srvversion.clone(),
        options: options(srv.srvoptions.as_deref()),
    }
}

/// The API's view of user mapping `um`.
pub(crate) fn user_mapping(um: &catalog::PgUserMapping) -> api::UserMapping {
    api::UserMapping {
        umid: um.oid,
        server: um.umserver,
        user: um.umuser,
        options: options(um.umoptions.as_deref()),
    }
}

/// The API's view of foreign table `relid`.
pub(crate) fn table(cat: &CatalogSnapshot, relid: Oid) -> Result<api::ForeignTable> {
    let missing = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for foreign table %u", relid
        )
    };
    let (rel, ft) = cat
        .rel(relid)
        .zip(cat.foreign_table(relid))
        .ok_or_else(missing)?;
    let srv = cat.server_by_oid(ft.ftserver).ok_or_else(missing)?;
    let fdw = cat.fdw_by_oid(srv.srvfdw).ok_or_else(missing)?;
    Ok(api::ForeignTable {
        relid,
        name: rel.relname.clone(),
        schema: (cat.namespace(rel.relnamespace)).map_or_else(String::new, |n| n.nspname.clone()),
        columns: (cat.columns(relid).iter())
            .map(|a| api::Attr {
                attnum: a.attnum,
                name: a.attname.clone(),
                typid: a.atttypid,
                typmod: a.atttypmod,
                collation: a.attcollation,
                not_null: a.attnotnull,
                dropped: a.attisdropped,
                generated: a.attgenerated != 0,
                options: options(a.attfdwoptions.as_deref()),
            })
            .collect(),
        options: options(ft.ftoptions.as_deref()),
        server: server(srv),
        wrapper: api::Wrapper {
            oid: fdw.oid,
            name: fdw.fdwname.clone(),
            options: options(fdw.fdwoptions.as_deref()),
        },
        relpages: rel.relpages.max(0) as u32,
        reltuples: rel.reltuples as f64,
        triggers: cat.triggers(relid).iter().map(|t| t.tgtype).collect(),
    })
}

fn var(v: &crate::nodes::Var) -> api::Var {
    api::Var {
        rti: v.varno,
        attno: v.varattno,
        typid: v.vartype,
        typmod: v.vartypmod,
        collation: v.varcollid,
        levelsup: v.varlevelsup,
    }
}

fn form(f: parser::ast::CoercionForm) -> api::CoercionForm {
    use parser::ast::CoercionForm as F;
    match f {
        F::ImplicitCast => api::CoercionForm::ImplicitCast,
        F::ExplicitCast => api::CoercionForm::ExplicitCast,
        _ => api::CoercionForm::Call,
    }
}

/// The API's view of expression `e`.
pub(crate) fn expr(e: &Expr) -> api::Expr {
    use crate::nodes::{OpKind, ParamKind};
    use parser::ast::{BoolExprType, NullTestType};
    let all = |args: &[Expr]| args.iter().map(expr).collect();
    let opt = |args: &[Option<Expr>]| args.iter().map(|a| a.as_ref().map(expr)).collect();
    match e {
        Expr::Var(v) => api::Expr::Var(var(v)),
        Expr::Const(c) => api::Expr::Const {
            typid: c.consttype,
            typmod: c.consttypmod,
            collation: c.constcollid,
            value: c.value.as_ref().map(ext::host::datum),
        },
        Expr::Param(p) if p.paramkind != ParamKind::Sublink => api::Expr::Param {
            kind: match p.paramkind {
                ParamKind::Extern => api::ParamKind::Extern,
                _ => api::ParamKind::Exec,
            },
            id: p.paramid as i32,
            typid: p.paramtype,
            typmod: p.paramtypmod,
            collation: p.paramcollid,
        },
        Expr::SubPlan(sp) if is_initplan(sp) => api::Expr::InitPlan {
            id: sp.plan_id as i32,
            typid: sp.typ,
            typmod: sp.typmod,
            collation: sp.collid,
        },
        Expr::Op(o) if o.kind == OpKind::Op => api::Expr::Op {
            opno: o.opno,
            funcid: o.opfuncid,
            result: o.opresulttype,
            collation: o.opcollid,
            input_collation: o.inputcollid,
            args: all(&o.args),
        },
        Expr::Op(o) if o.kind == OpKind::Distinct => api::Expr::Distinct {
            opno: o.opno,
            funcid: o.opfuncid,
            input_collation: o.inputcollid,
            args: all(&o.args),
        },
        Expr::Func(f) => api::Expr::Func {
            funcid: f.funcid,
            result: f.funcresulttype,
            typmod: e.typmod(),
            collation: f.funccollid,
            input_collation: f.inputcollid,
            variadic: f.funcvariadic,
            format: form(f.funcformat),
            args: all(&f.args),
        },
        Expr::Bool(b) => api::Expr::Bool {
            op: match b.boolop {
                BoolExprType::And => api::BoolOp::And,
                BoolExprType::Or => api::BoolOp::Or,
                BoolExprType::Not => api::BoolOp::Not,
            },
            args: all(&b.args),
        },
        Expr::NullTest(n) => api::Expr::NullTest {
            arg: Box::new(expr(&n.arg)),
            is_null: n.nulltesttype == NullTestType::IsNull,
            arg_is_row: n.argisrow,
        },
        Expr::ScalarArrayOp(s) => api::Expr::ScalarArrayOp {
            opno: s.opno,
            funcid: s.opfuncid,
            use_or: s.use_or,
            input_collation: s.inputcollid,
            args: all(&s.args),
        },
        Expr::Relabel(r) => api::Expr::Relabel {
            arg: Box::new(expr(&r.arg)),
            result: r.resulttype,
            typmod: r.resulttypmod,
            collation: r.resultcollid,
            implicit: r.relabelformat == parser::ast::CoercionForm::ImplicitCast,
        },
        Expr::ArrayCoerce(a) => api::Expr::ArrayCoerce {
            arg: Box::new(expr(&a.arg)),
            elem: Box::new(expr(&a.elemexpr)),
            result: a.resulttype,
            typmod: a.resulttypmod,
            collation: a.resultcollid,
            implicit: a.coerceformat == parser::ast::CoercionForm::ImplicitCast,
        },
        Expr::Case(c) => api::Expr::Case {
            result: c.casetype,
            typmod: e.typmod(),
            collation: c.casecollid,
            arg: c.arg.as_ref().map(|a| Box::new(expr(a))),
            whens: (c.args.iter())
                .map(|w| (expr(&w.expr), expr(&w.result)))
                .collect(),
            default: Box::new(expr(&c.defresult)),
        },
        Expr::CaseTest(c) => api::Expr::CaseTest {
            typid: c.type_id,
            typmod: c.type_mod,
            collation: c.collation,
        },
        Expr::Array(a) => api::Expr::Array {
            typid: a.array_typeid,
            element: a.element_typeid,
            typmod: e.typmod(),
            collation: a.array_collid,
            elements: all(&a.elements),
            multidims: a.multidims,
        },
        Expr::SubscriptingRef(s) => api::Expr::Subscript {
            result: s.refrestype,
            typmod: s.reftypmod,
            collation: s.refcollid,
            container: Box::new(expr(&s.refexpr)),
            upper: opt(&s.refupperindexpr),
            lower: opt(&s.reflowerindexpr),
            assign: s.refassgnexpr.is_some(),
        },
        Expr::Aggref(a) => api::Expr::Aggref(Box::new(api::Aggref {
            aggfnoid: a.aggfnoid,
            result: a.aggtype,
            collation: a.aggcollid,
            input_collation: a.inputcollid,
            levelsup: a.agglevelsup,
            kind: a.aggkind,
            star: a.aggstar,
            variadic: a.aggvariadic,
            distinct: !a.aggdistinct.is_empty(),
            direct_args: all(&a.aggdirectargs),
            args: (a.args.iter())
                .map(|t| (expr(&t.expr), t.resjunk))
                .collect(),
            order: (a.aggorder.iter())
                .map(|sc| api::AggSort {
                    arg: crate::plan::sort_group_col(&a.args, sc),
                    sortop: sc.sortop,
                    nulls_first: sc.nulls_first,
                })
                .collect(),
            filter: a.aggfilter.as_ref().map(expr),
        })),
        Expr::GroupingFunc(_) => api::Expr::Grouping,
        _ => api::Expr::Other {
            typid: e.typ(),
            typmod: e.typmod(),
            collation: e.collation(),
            args: e.children().into_iter().map(expr).collect(),
        },
    }
}

/// An uncorrelated expression sublink (set up as an initplan by stock).
fn is_initplan(sp: &crate::nodes::SubPlan) -> bool {
    sp.sub_link_type == crate::nodes::SubLinkType::Expr
        && sp.par_params.is_empty()
        && sp.args.is_empty()
}

/// The expression `v` is the view of: a part of one of `roots` (the
/// expressions the wrapper was given), or a column.
pub(crate) fn unview(v: &api::Expr, roots: &[Expr]) -> Option<Expr> {
    let mut found = None;
    for r in roots {
        crate::nodes::walk_expr(r, 0, &mut |e, _| {
            if found.is_none() && expr(e) == *v {
                found = Some(e.clone());
            }
            found.is_none()
        });
        if found.is_some() {
            return found;
        }
    }
    match v {
        api::Expr::Var(x) => {
            let mut e = crate::analyze::var(x.rti, x.attno, x.typid, x.typmod, x.collation);
            if let Expr::Var(v) = &mut e {
                v.varlevelsup = x.levelsup;
            }
            Some(e)
        }
        _ => None,
    }
}

fn unview_all(vs: &[api::Expr], roots: &[Expr]) -> Result<Vec<Expr>> {
    (vs.iter())
        .map(|v| {
            unview(v, roots).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "foreign-data wrapper returned an expression it was not given"
                )
            })
        })
        .collect()
}

fn cost_params(cp: &Params) -> api::CostParams {
    api::CostParams {
        seq_page_cost: cp.seq_page_cost,
        random_page_cost: cp.random_page_cost,
        cpu_tuple_cost: cp.cpu_tuple_cost,
        cpu_operator_cost: cp.cpu_operator_cost,
        parallel_setup_cost: cp.parallel_setup_cost,
        parallel_tuple_cost: cp.parallel_tuple_cost,
    }
}

fn qual_cost(q: QualCost) -> api::QualCost {
    api::QualCost {
        startup: q.startup,
        per_tuple: q.per_tuple,
    }
}

fn row(r: Vec<Option<ext::Datum>>) -> Row {
    ext::host::host_opt_datums(r)
}

/// The search path deparsing and planning calls see.
fn pg_catalog_path() -> catalog::SearchPath {
    catalog::SearchPath {
        path: vec![catalog::PG_CATALOG_NAMESPACE],
        creation: None,
        temp_creation_pending: false,
        temp: None,
        role: 0,
        backend: None,
    }
}

/// A planning call's [`ext::Cx`]: the session of `pcx`, if any (remote
/// estimates, the wrapper's session state).
fn with_plan_cx<R>(cat: &CatalogSnapshot, pcx: Option<&PlanCx>, f: impl FnOnce(&ExtCx) -> R) -> R {
    let sp = pg_catalog_path();
    let io = crate::exec::typeio::IoCx {
        cat,
        sp: &sp,
        cfg: Default::default(),
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        env: pcx.map(|p| p.env),
    };
    f(&ExtCx::new(Some(&io)))
}

/// The planner as the API's [`api::Planner`] for one call: `roots` are
/// the expressions given (the views it is asked about come from them).
pub(crate) struct HostPlanner<'a> {
    pub cat: &'a CatalogSnapshot,
    pub est: Option<&'a crate::explain::Estimator<'a>>,
    pub lvl: usize,
    pub cp: Params,
    pub pcx: Option<&'a PlanCx<'a>>,
    pub target: Option<&'a TargetFn<'a>>,
    pub roots: RefCell<Vec<Expr>>,
}

/// The target list of a set of range table indexes (a join's).
pub(crate) type TargetFn<'a> = dyn Fn(&BTreeSet<usize>) -> Vec<Expr> + 'a;

impl<'a> HostPlanner<'a> {
    pub(crate) fn new(cat: &'a CatalogSnapshot, cp: Params, pcx: Option<&'a PlanCx<'a>>) -> Self {
        HostPlanner {
            cat,
            est: None,
            lvl: 0,
            cp,
            pcx,
            target: None,
            roots: Default::default(),
        }
    }

    pub(crate) fn of(est: &'a crate::explain::Estimator<'a>, lvl: usize) -> Self {
        HostPlanner {
            est: Some(est),
            lvl,
            ..HostPlanner::new(est.cat, est.cp, est.fdw.as_deref())
        }
    }

    /// Views of `es`, remembered as roots.
    fn view<'e>(&self, es: impl IntoIterator<Item = &'e Expr>) -> Vec<api::Expr> {
        let mut roots = self.roots.borrow_mut();
        (es.into_iter())
            .map(|e| {
                roots.push(e.clone());
                expr(e)
            })
            .collect()
    }

    fn unview(&self, vs: &[api::Expr]) -> Vec<Expr> {
        let roots = self.roots.borrow();
        vs.iter().filter_map(|v| unview(v, &roots)).collect()
    }
}

impl api::Planner for HostPlanner<'_> {
    fn selectivity(&self, quals: &[api::Expr]) -> f64 {
        let qs = self.unview(quals);
        match self.est {
            Some(est) => est.selectivity(&qs.iter().collect::<Vec<_>>(), self.lvl),
            None => 1.0,
        }
    }

    fn qual_cost(&self, quals: &[api::Expr]) -> api::QualCost {
        let qs = self.unview(quals);
        qual_cost((self.cp).qual_cost(self.cat, &qs, &|_| Default::default()))
    }

    fn target(&self, rels: &[usize]) -> Vec<api::Expr> {
        let Some(t) = self.target else {
            return Vec::new();
        };
        self.view(&t(&rels.iter().copied().collect()))
    }

    fn sort_cost(&self, input_cost: f64, rows: f64, width: i32, limit: Option<f64>) -> (f64, f64) {
        let e = self.cp.sort(
            crate::plan::cost::Est {
                startup: 0.0,
                total: input_cost,
                rows,
                width,
            },
            limit,
        );
        (e.startup, e.total)
    }

    fn state(&self, key: &str, init: &mut dyn FnMut() -> Rc<dyn Any>) -> Rc<dyn Any> {
        match self.pcx {
            Some(p) => (p.memo.borrow_mut())
                .entry(key.to_string())
                .or_insert_with(init)
                .clone(),
            None => init(),
        }
    }
}

/// The planner's join type as the API's.
fn join_type(jt: parser::ast::JoinType) -> ext::hooks::JoinType {
    use ext::hooks::JoinType as J;
    use parser::ast::JoinType as P;
    match jt {
        P::Inner => J::Inner,
        P::Left => J::Left,
        P::Full => J::Full,
        P::Right => J::Right,
        P::Semi => J::Semi,
        P::Anti => J::Anti,
        _ => J::Inner,
    }
}

/// A wrapper's join-pushdown state of a relation ([`RelPrivate`]): its
/// path, and the expressions the path's views came from.
struct RelState {
    path: api::ForeignPath,
    roots: Vec<Expr>,
}

/// Keep a planning error for the planner to raise ([`PlanCx::take_error`]).
fn keep_error<T>(pcx: Option<&PlanCx>, r: ext::Result<T>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            if let Some(p) = pcx {
                p.error.borrow_mut().get_or_insert(ext::host::host_error(e));
            }
            None
        }
    }
}

fn sort_keys(keys: &[SortSpec], view: impl Fn(&Expr) -> api::Expr) -> Vec<api::PathKey> {
    (keys.iter())
        .map(|k| api::PathKey {
            members: vec![view(k.expr)],
            sortop: k.sortop,
            nulls_first: k.nulls_first,
        })
        .collect()
}

fn operation(op: CmdType) -> api::Operation {
    match op {
        CmdType::Insert => api::Operation::Insert,
        CmdType::Update => api::Operation::Update,
        _ => api::Operation::Delete,
    }
}

impl Routine {
    fn view_rel<'t>(
        t: &'t api::ForeignTable,
        rel: &'t ForeignRel,
        quals: &'t [api::Expr],
    ) -> api::ForeignRel<'t> {
        api::ForeignRel {
            table: t,
            rti: rel.rti,
            attrs: rel.cols,
            quals,
            width: rel.width,
            user: rel.user,
            lock: match rel.lock {
                " FOR UPDATE" => api::RowLock::Update,
                " FOR SHARE" => api::RowLock::Share,
                _ => api::RowLock::None,
            },
        }
    }

    /// `GetForeignRelSize` (a wrapper error is kept for the planner).
    pub(crate) fn get_rel_size(
        &self,
        rel: &ForeignRel,
        quals: &[&Expr],
        pcx: Option<&PlanCx>,
    ) -> RelSize {
        let Ok(t) = table(rel.cat, rel.relid) else {
            return RelSize::default();
        };
        let views: Vec<api::Expr> = quals.iter().map(|q| expr(q)).collect();
        let r = with_plan_cx(rel.cat, pcx, |cx| {
            self.0.get_rel_size(cx, &Self::view_rel(&t, rel, &views))
        });
        let s = keep_error(pcx, r).unwrap_or_default();
        RelSize {
            tuples: s.tuples,
            pages: s.pages,
        }
    }

    /// `GetForeignPaths` as the Estimator costs scan `scan`: the path
    /// with its sort keys (none: the unsorted one).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scan_path(
        &self,
        rel: &ForeignRel,
        quals: &[&Expr],
        size: &RelSize,
        restrict: QualCost,
        rows: f64,
        scan: &ForeignScan,
        planner: &HostPlanner,
    ) -> Option<ForeignPath> {
        let t = table(rel.cat, rel.relid).ok()?;
        let views = planner.view(quals.iter().copied());
        let keys: Vec<api::PathKey> = (scan.keys.iter())
            .map(|(e, sortop, nulls_first)| api::PathKey {
                members: planner.view([e]),
                sortop: *sortop,
                nulls_first: *nulls_first,
            })
            .collect();
        let path = self.paths(
            rel,
            &t,
            &views,
            size,
            restrict,
            rows,
            &keys,
            (&[], &[]),
            planner,
        )?;
        Some(ForeignPath {
            startup: path.startup_cost,
            total: path.total_cost,
            rows: path.rows.map(|r| (r, path.width.unwrap_or(rel.width))),
        })
    }

    /// The wrapper's path sorted on `keys` (or the unsorted one).
    #[allow(clippy::too_many_arguments)]
    fn paths(
        &self,
        rel: &ForeignRel,
        t: &api::ForeignTable,
        quals: &[api::Expr],
        size: &RelSize,
        restrict: QualCost,
        rows: f64,
        keys: &[api::PathKey],
        (param_clauses, required_outer): (&[api::Expr], &[usize]),
        planner: &HostPlanner,
    ) -> Option<api::ForeignPath> {
        let size = api::RelSize {
            tuples: size.tuples,
            pages: size.pages,
        };
        let useful = [keys.to_vec()];
        let p = api::PathCx {
            size: &size,
            rows,
            restrict_cost: qual_cost(restrict),
            costs: cost_params(&planner.cp),
            planner,
            useful_pathkeys: if keys.is_empty() { &[] } else { &useful },
            param_clauses,
            required_outer,
        };
        let paths = with_plan_cx(rel.cat, planner.pcx, |cx| {
            self.0.get_paths(cx, &Self::view_rel(t, rel, quals), &p)
        });
        let paths = keep_error(planner.pcx, paths)?;
        paths.into_iter().find(|p| p.pathkeys == keys)
    }

    /// `GetForeignPaths`' path sorted on `keys` (`add_paths_with_pathkeys_for_rel`),
    /// planned (`GetForeignPlan`): `scan` (with quals `quals`) returning
    /// its rows in that order, if the wrapper can.
    pub(crate) fn sorted_scan(
        &self,
        rel: &ForeignRel,
        quals: &[&Expr],
        scan: &ForeignScan,
        keys: &[SortSpec],
        planner: &HostPlanner,
    ) -> Option<ForeignScan> {
        let t = table(rel.cat, rel.relid).ok()?;
        let views = planner.view(quals.iter().copied());
        let pk = sort_keys(keys, |e| planner.view([e]).remove(0));
        let size = RelSize::default();
        let path = self.paths(
            rel,
            &t,
            &views,
            &size,
            QualCost::default(),
            0.0,
            &pk,
            (&[], &[]),
            planner,
        )?;
        let plan = with_plan_cx(rel.cat, planner.pcx, |cx| {
            (self.0).get_plan(cx, &Self::view_rel(&t, rel, &views), Some(&path), &views)
        });
        let plan = keep_error(planner.pcx, plan)?;
        let roots = planner.roots.borrow();
        Some(ForeignScan {
            private: plan.private,
            exprs: unview_all(&plan.exprs, &roots).ok()?,
            keys: (keys.iter())
                .map(|k| (k.expr.clone(), k.sortop, k.nulls_first))
                .collect(),
            sorted: true,
            ..scan.clone()
        })
    }

    /// `GetForeignPaths`' path parameterized by the relations `req` (its
    /// join clauses `ppi`, their outer Vars as Params), planned
    /// (`GetForeignPlan` with `base` then `ppi`, ordered by
    /// `order_qual_clauses`: `quals`): the scan, the quals the executor
    /// checks, and its estimates (startup, total cost, rows).
    #[allow(clippy::type_complexity)]
    pub(crate) fn param_scan(
        &self,
        rel: &ForeignRel,
        (base, ppi, quals): (&[Expr], &[Expr], Vec<Expr>),
        req: &[usize],
        planner: &HostPlanner,
    ) -> Option<(ForeignScan, Vec<Expr>, (f64, f64, f64))> {
        let t = table(rel.cat, rel.relid).ok()?;
        let base_refs: Vec<&Expr> = base.iter().collect();
        let size = self.get_rel_size(rel, &base_refs, planner.pcx);
        let views = planner.view(base);
        let pviews = planner.view(ppi);
        let sel = api::Planner::selectivity(planner, &views);
        let restrict = (planner.cp).qual_cost(rel.cat, base, &|_| Default::default());
        let rows = api::clamp_row_est(size.tuples * sel);
        let path = self.paths(
            rel,
            &t,
            &views,
            &size,
            restrict,
            rows,
            &[],
            (&pviews, req),
            planner,
        )?;
        if path.required_outer.is_empty() {
            return None;
        }
        let (local, private, exprs) = self.get_plan(rel, quals.clone(), planner.pcx).ok()?;
        let remote = quals.into_iter().filter(|q| !local.contains(q)).collect();
        let est = (
            path.startup_cost,
            path.total_cost,
            path.rows.unwrap_or(rows),
        );
        let scan = ForeignScan {
            private,
            exprs,
            operation: None,
            remote,
            cost: Some(est),
            sorted: false,
            keys: Vec::new(),
            lock: rel.lock,
            async_capable: false,
            attrs: rel.cols.to_vec(),
            user: rel.user,
            names: Vec::new(),
        };
        Some((scan, local, est))
    }

    /// `GetForeignPlan` of the unsorted path: the quals the executor
    /// checks, `fdw_private` and `fdw_exprs`.
    #[allow(clippy::type_complexity)]
    pub(crate) fn get_plan(
        &self,
        rel: &ForeignRel,
        quals: Vec<Expr>,
        pcx: Option<&PlanCx>,
    ) -> Result<(Vec<Expr>, Vec<String>, Vec<Expr>)> {
        let t = table(rel.cat, rel.relid)?;
        let views: Vec<api::Expr> = quals.iter().map(expr).collect();
        let plan = with_plan_cx(rel.cat, pcx, |cx| {
            host_result((self.0).get_plan(cx, &Self::view_rel(&t, rel, &views), None, &views))
        })?;
        let exprs = unview_all(&plan.exprs, &quals)?;
        let local = (plan.local_quals.iter())
            .filter_map(|&i| quals.get(i).cloned())
            .collect();
        Ok((local, plan.private, exprs))
    }

    /// A base relation's path for join pushdown (`None`: it can't be
    /// joined remotely).
    pub(crate) fn base_private(&self, b: &BaseRel, planner: &HostPlanner) -> Option<RelPrivate> {
        let quals: Vec<&Expr> = b.local.iter().chain(b.remote).collect();
        let size = self.get_rel_size(&b.rel, &quals, planner.pcx);
        let t = table(b.rel.cat, b.rel.relid).ok()?;
        let views = planner.view(quals.iter().copied());
        let path = self.paths(
            &b.rel,
            &t,
            &views,
            &size,
            b.restrict,
            b.rows,
            &[],
            (&[], &[]),
            planner,
        )?;
        Some(Rc::new(RelState {
            path,
            roots: planner.roots.borrow().clone(),
        }))
    }

    /// `GetForeignJoinPaths`: the wrapper's paths of the join, each with
    /// its state and the index in `lists` of its order (`None`: unsorted).
    pub(crate) fn get_join_paths(
        &self,
        j: &JoinRel,
        lists: &[Vec<(Vec<&Expr>, Oid, bool)>],
    ) -> Vec<(RelPrivate, ForeignPath, Option<usize>)> {
        let (Some(o), Some(i)) = (
            j.outer.downcast_ref::<RelState>(),
            j.inner.downcast_ref::<RelState>(),
        ) else {
            return Vec::new();
        };
        let mut planner = HostPlanner::of(j.est, j.lvl);
        planner.target = Some(j.target);
        planner.roots = RefCell::new([o.roots.clone(), i.roots.clone()].concat());
        let clauses: Vec<(api::Expr, bool)> = (j.restrict.iter())
            .map(|&(e, pushed)| (planner.view([e]).remove(0), pushed))
            .collect();
        let useful: Vec<Vec<api::PathKey>> = (lists.iter())
            .map(|keys| {
                (keys.iter())
                    .map(|(ems, sortop, nulls_first)| api::PathKey {
                        members: planner.view(ems.iter().copied()),
                        sortop: *sortop,
                        nulls_first: *nulls_first,
                    })
                    .collect()
            })
            .collect();
        let jr = api::JoinRel {
            jointype: join_type(j.jointype),
            outer: &o.path,
            inner: &i.path,
            clauses: &clauses,
            rows: j.rows,
            width: j.width,
            phv_inside: j.phv_inside,
            alias_index: j.index,
            useful_pathkeys: &useful,
            costs: cost_params(j.cp),
            planner: &planner,
        };
        let paths = with_plan_cx(j.cat, planner.pcx, |cx| self.0.get_join_paths(cx, &jr));
        let Some(paths) = keep_error(planner.pcx, paths) else {
            return Vec::new();
        };
        let roots = planner.roots.borrow().clone();
        (paths.into_iter())
            .filter_map(|p| {
                let list = match p.pathkeys.is_empty() {
                    true => None,
                    false => Some(useful.iter().position(|u| *u == p.pathkeys)?),
                };
                let fp = ForeignPath {
                    startup: p.startup_cost,
                    total: p.total_cost,
                    rows: p.rows.map(|r| (r, p.width.unwrap_or(j.width))),
                };
                let state: RelPrivate = Rc::new(RelState {
                    path: p,
                    roots: roots.clone(),
                });
                Some((state, fp, list))
            })
            .collect()
    }

    /// `GetForeignPlan` of a join relation: its quals the executor checks,
    /// `fdw_private` and `fdw_exprs`; `target` gives the columns a
    /// relation (by its base relations) returns, the join's first.
    #[allow(clippy::type_complexity)]
    pub(crate) fn get_join_plan(
        &self,
        cat: &CatalogSnapshot,
        cp: Params,
        pcx: Option<&PlanCx>,
        private: &RelPrivate,
        target: &dyn Fn(&BTreeSet<usize>) -> Vec<Expr>,
    ) -> Result<(Vec<Expr>, Vec<String>, Vec<Expr>)> {
        let s = private.downcast_ref::<RelState>().ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "foreign join path is not the wrapper's"
            )
        })?;
        let mut planner = HostPlanner::new(cat, cp, pcx);
        planner.target = Some(target);
        planner.roots = RefCell::new(s.roots.clone());
        let plan = with_plan_cx(cat, pcx, |cx| {
            host_result(self.0.get_rel_plan(cx, &s.path, &planner))
        })?;
        let roots = planner.roots.borrow();
        Ok((
            unview_all(&plan.local_quals, &roots)?,
            plan.private,
            unview_all(&plan.exprs, &roots)?,
        ))
    }

    /// The tables of an upper relation's input.
    fn relations(
        cat: &CatalogSnapshot,
        relid: Oid,
        rels: &[(usize, Oid)],
    ) -> Option<Vec<(usize, api::ForeignTable)>> {
        match rels.is_empty() {
            true => Some(vec![(0, table(cat, relid).ok()?)]),
            false => (rels.iter())
                .map(|&(r, o)| Some((r, table(cat, o).ok()?)))
                .collect(),
        }
    }

    /// `GetForeignUpperPaths` of `stage` and the plan of its first path.
    fn upper(
        &self,
        cat: &CatalogSnapshot,
        u: &api::UpperRel,
        planner: &HostPlanner,
    ) -> Option<(api::ForeignPath, api::RelPlan)> {
        let r = with_plan_cx(cat, planner.pcx, |cx| -> ext::Result<_> {
            let Some(path) = self.0.get_upper_paths(cx, u)?.into_iter().next() else {
                return Ok(None);
            };
            let plan = self.0.get_rel_plan(cx, &path, planner)?;
            Ok(Some((path, plan)))
        });
        keep_error(planner.pcx, r).flatten()
    }

    /// `GetForeignUpperPaths(UPPERREL_GROUP_AGG)`: the scan doing the
    /// grouping and aggregation too.
    pub(crate) fn push_group(&self, g: &GroupRel) -> Option<GroupPlan> {
        let planner = HostPlanner::of(g.est, g.lvl);
        let rels = Self::relations(g.cat, g.relid, g.rels)?;
        let relations: Vec<(usize, &api::ForeignTable)> =
            rels.iter().map(|(r, t)| (*r, t)).collect();
        let input_exprs = planner.view(&g.scan.exprs);
        let target: Vec<(api::Expr, u32)> = (g.target.iter())
            .map(|&(e, r)| (planner.view([e]).remove(0), r))
            .collect();
        let having = planner.view(&g.having);
        let input = api::ForeignPath {
            startup_cost: g.cost.0,
            total_cost: g.cost.1,
            rows: Some(g.cost.2),
            private: g.scan.private.clone(),
            ..Default::default()
        };
        let u = api::UpperRel {
            stage: api::UpperStage::GroupAgg,
            input: &input,
            input_exprs: &input_exprs,
            relations: &relations,
            input_local_quals: g.local,
            target: &target,
            having: &having,
            group: &g.group,
            group_est: api::GroupEst {
                groups: g.groups,
                keys: g.ngroup_cols,
                trans: qual_cost(g.trans),
                fin: qual_cost(g.fin),
                input_target: qual_cost(g.input_target),
                target: qual_cost(g.target_cost),
            },
            sort: &[],
            limit: None,
            limit_est: (0.0, 0.0),
            group_sorted: None,
            costs: cost_params(g.cp),
            planner: &planner,
        };
        let (path, plan) = self.upper(g.cat, &u, &planner)?;
        let roots = planner.roots.borrow();
        Some(GroupPlan {
            scan: ForeignScan {
                private: plan.private,
                exprs: unview_all(&plan.exprs, &roots).ok()?,
                operation: None,
                remote: Vec::new(),
                cost: None,
                sorted: false,
                keys: Vec::new(),
                lock: "",
                async_capable: false,
                attrs: Vec::new(),
                user: g.scan.user,
                names: Vec::new(),
            },
            tlist: unview_all(&plan.tlist, &roots).ok()?,
            local: unview_all(&plan.local_quals, &roots).ok()?,
            cost: (
                path.startup_cost,
                path.total_cost,
                path.rows.unwrap_or(g.groups),
            ),
        })
    }

    /// `GetForeignUpperPaths(UPPERREL_ORDERED / UPPERREL_FINAL)`: the scan
    /// doing the ORDER BY and LIMIT too, and its estimates.
    pub(crate) fn push_final(&self, f: &FinalRel) -> Option<(ForeignScan, (f64, f64, f64))> {
        if f.limit.is_some() && f.ties {
            return None;
        }
        let planner = HostPlanner::new(f.cat, *f.cp, f.pcx);
        let rels = Self::relations(f.cat, f.relid, f.rels)?;
        let relations: Vec<(usize, &api::ForeignTable)> =
            rels.iter().map(|(r, t)| (*r, t)).collect();
        let input_exprs = planner.view(&f.scan.exprs);
        let sort = sort_keys(&f.sort, |e| planner.view([e]).remove(0));
        let limit_views: Option<(Option<api::Expr>, Option<api::Expr>)> = f.limit.map(|(o, c)| {
            (
                o.map(|e| planner.view([e]).remove(0)),
                c.map(|e| planner.view([e]).remove(0)),
            )
        });
        let input = api::ForeignPath {
            startup_cost: f.cost.0,
            total_cost: f.cost.1,
            rows: Some(f.cost.2),
            width: Some(f.width),
            private: f.scan.private.clone(),
            ..Default::default()
        };
        let u = api::UpperRel {
            stage: match f.limit {
                Some(_) => api::UpperStage::Final,
                None => api::UpperStage::Ordered,
            },
            input: &input,
            input_exprs: &input_exprs,
            relations: &relations,
            input_local_quals: f.local,
            target: &[],
            having: &[],
            group: &[],
            group_est: Default::default(),
            sort: &sort,
            limit: limit_views.as_ref().map(|(o, c)| (o.as_ref(), c.as_ref())),
            limit_est: f.limit_est,
            group_sorted: f.group_sorted,
            costs: cost_params(f.cp),
            planner: &planner,
        };
        let (path, plan) = self.upper(f.cat, &u, &planner)?;
        let roots = planner.roots.borrow();
        let c = (
            path.startup_cost,
            path.total_cost,
            path.rows.unwrap_or(f.cost.2),
        );
        Some((
            ForeignScan {
                private: plan.private,
                exprs: unview_all(&plan.exprs, &roots).ok()?,
                cost: Some(c),
                sorted: f.scan.sorted || !f.sort.is_empty(),
                async_capable: false,
                ..f.scan.clone()
            },
            c,
        ))
    }

    /// Whether the planner considers parameterized scans of `relid`.
    pub(crate) fn param_paths(&self, cat: &CatalogSnapshot, relid: Oid) -> bool {
        table(cat, relid).is_ok_and(|t| with_plan_cx(cat, None, |cx| self.0.param_paths(cx, &t)))
    }

    /// `IsForeignPathAsyncCapable` of a scan of `relid` (or a join or
    /// upper relation over it).
    pub(crate) fn is_async_capable(&self, cat: &CatalogSnapshot, relid: Oid) -> bool {
        table(cat, relid)
            .is_ok_and(|t| with_plan_cx(cat, None, |cx| self.0.is_async_capable(cx, &t)))
    }

    /// `BeginForeignScan`.
    pub(crate) fn begin_scan(
        &self,
        cx: &ExecCx,
        relid: Oid,
        cols: &[i16],
        scan: &ForeignScan,
        args: &[(Oid, Option<types::Datum>)],
    ) -> Result<Box<dyn ForeignScanState>> {
        let t = table(cx.io.cat, relid)?;
        let params: Vec<(Oid, Option<ext::Datum>)> = (args.iter())
            .map(|(t, d)| (*t, d.as_ref().map(ext::host::datum)))
            .collect();
        let desc = api::ScanDesc {
            table: &t,
            attrs: cols,
            private: &scan.private,
            params: &params,
            user: scan.user,
            columns: &scan.names,
        };
        let state = host_result(self.0.begin_scan(&ExtCx::exec(cx), &desc))?;
        Ok(Box::new(ExtScan(state)))
    }

    /// `ExplainForeignScan`.
    pub(crate) fn explain_scan(
        &self,
        cx: &dyn ext::Cx,
        cat: &CatalogSnapshot,
        relid: Oid,
        scan: &ForeignScan,
        es: &mut dyn ext::hooks::ExplainState,
    ) -> Result<()> {
        let t = table(cat, relid)?;
        let desc = api::ScanDesc {
            table: &t,
            attrs: &[],
            private: &scan.private,
            params: &[],
            user: scan.user,
            columns: &[],
        };
        host_result(self.0.explain_scan(cx, &desc, es))
    }

    /// `ExplainForeignModify`.
    pub(crate) fn explain_modify(
        &self,
        cx: &dyn ext::Cx,
        private: &[String],
        es: &mut dyn ext::hooks::ExplainState,
    ) -> Result<()> {
        host_result(self.0.explain_modify(cx, private, es))
    }

    /// `AnalyzeForeignTable`: the table's pages if it can be analyzed.
    pub(crate) fn analyze_table(&self, cx: &ExecCx, relid: Oid) -> Result<Option<u32>> {
        host_result(self.0.analyze(&ExtCx::exec(cx), &table(cx.io.cat, relid)?))
    }

    /// `ImportForeignStatistics`: the table's reltuples if it imported them.
    pub(crate) fn import_statistics(
        &self,
        cx: &ExecCx,
        relid: Oid,
        va_cols: &[String],
        verbose: bool,
    ) -> Result<Option<f64>> {
        let t = table(cx.io.cat, relid)?;
        host_result(
            self.0
                .import_statistics(&ExtCx::exec(cx), &t, va_cols, verbose),
        )
    }

    /// The `AcquireSampleRowsFunc` [`Self::analyze_table`] stands for.
    pub(crate) fn acquire_sample_rows(
        &self,
        cx: &ExecCx,
        relid: Oid,
        targrows: usize,
    ) -> Result<(Vec<Row>, f64)> {
        let t = table(cx.io.cat, relid)?;
        let s = host_result(self.0.acquire_sample_rows(&ExtCx::exec(cx), &t, targrows))?;
        Ok((s.rows.into_iter().map(row).collect(), s.total_rows))
    }

    /// `ImportForeignSchema`.
    pub(crate) fn import_schema(
        &self,
        cx: &ExecCx,
        stmt: &parser::ast::ImportForeignSchemaStmt,
        serverid: Oid,
    ) -> Option<Result<Vec<String>>> {
        use parser::ast::ImportForeignSchemaType as T;
        let srv = server(cx.io.cat.server_by_oid(serverid)?);
        let tables: Vec<String> = stmt.table_list.iter().map(|r| r.relname.clone()).collect();
        let opts: api::Options = (stmt.options.iter())
            .map(|d| (d.defname.clone(), crate::foreigncmds::def_string(d)))
            .collect();
        let s = api::ImportSchema {
            server: &srv,
            remote_schema: &stmt.remote_schema,
            local_schema: &stmt.local_schema,
            list: match stmt.list_type {
                T::All => None,
                T::LimitTo => Some((true, &tables)),
                T::Except => Some((false, &tables)),
            },
            options: &opts,
        };
        (self.0)
            .import_foreign_schema(&ExtCx::exec(cx), &s)
            .map(host_result)
    }

    pub(crate) fn can_truncate(&self) -> bool {
        self.0.can_truncate()
    }

    /// `ExecForeignTruncate` of `relids`, all of one server.
    pub(crate) fn exec_truncate(
        &self,
        cx: &ExecCx,
        relids: &[Oid],
        cascade: bool,
        restart_seqs: bool,
    ) -> Result<()> {
        let tables = (relids.iter())
            .map(|&r| table(cx.io.cat, r))
            .collect::<Result<Vec<_>>>()?;
        let refs: Vec<&api::ForeignTable> = tables.iter().collect();
        host_result(
            self.0
                .exec_truncate(&ExtCx::exec(cx), &refs, cascade, restart_seqs),
        )
    }

    pub(crate) fn can_modify(&self) -> bool {
        self.0.can_modify()
    }

    /// `PlanForeignModify`.
    pub(crate) fn plan_modify(&self, m: &ModifyRel) -> Result<Option<Vec<String>>> {
        if !self.0.can_modify() {
            return Ok(None);
        }
        let t = table(m.cat, m.relid)?;
        let mr = api::ModifyRel {
            table: &t,
            operation: operation(m.operation),
            updated: &m.updated,
            returning: &m.returning,
            do_nothing: m.do_nothing,
            plain: m.plain,
        };
        with_plan_cx(m.cat, None, |cx| host_result(self.0.plan_modify(cx, &mr)))
    }

    /// `PlanDirectModify`.
    pub(crate) fn plan_direct(&self, d: &super::DirectRel) -> Result<Option<Vec<String>>> {
        let t = table(d.cat, d.relid)?;
        let set: Vec<(i16, api::Expr)> = d.set.iter().map(|(a, e)| (*a, expr(e))).collect();
        let quals: Vec<api::Expr> = d.quals.iter().map(expr).collect();
        let (rels, others) = match &d.join {
            Some((rels, others)) => (
                (rels.iter())
                    .map(|&(r, o)| Ok((r, table(d.cat, o)?)))
                    .collect::<Result<Vec<_>>>()?,
                others.iter().map(expr).collect(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let relations: Vec<(usize, &api::ForeignTable)> =
            rels.iter().map(|(r, t)| (*r, t)).collect();
        let dr = api::DirectRel {
            table: &t,
            rti: d.rti,
            operation: operation(d.operation),
            set: &set,
            returning: &d.returning,
            scan_private: d.scan,
            quals: &quals,
            join: d.join.as_ref().map(|_| api::DirectJoin {
                relations: &relations,
                others: &others,
            }),
        };
        with_plan_cx(d.cat, None, |cx| {
            host_result(self.0.plan_direct_modify(cx, &dr))
        })
    }

    /// `BeginDirectModify`, `IterateDirectModify`.
    pub(crate) fn exec_direct(
        &self,
        cx: &ExecCx,
        relid: Oid,
        private: &[String],
        args: &[(Oid, Option<types::Datum>)],
    ) -> Result<(u64, Vec<Row>)> {
        let t = table(cx.io.cat, relid)?;
        let params: Vec<(Oid, Option<ext::Datum>)> = (args.iter())
            .map(|(t, d)| (*t, d.as_ref().map(ext::host::datum)))
            .collect();
        let desc = api::ScanDesc {
            table: &t,
            attrs: &[],
            private,
            params: &params,
            // ponytail: direct modify runs as the current user, not a
            // view owner (stock: the target's checkAsUser)
            user: 0,
            columns: &[],
        };
        let (n, rows) = host_result(self.0.begin_direct_modify(&ExtCx::exec(cx), &desc))?;
        Ok((n, rows.into_iter().map(row).collect()))
    }

    /// `BeginForeignModify` / `BeginForeignInsert`.
    pub(crate) fn begin_modify(
        &self,
        cx: &ExecCx,
        relid: Oid,
        op: CmdType,
        private: &[String],
    ) -> Result<Box<dyn ForeignModifyState>> {
        let t = table(cx.io.cat, relid)?;
        let m = host_result(
            self.0
                .begin_modify(&ExtCx::exec(cx), &t, operation(op), private),
        )?;
        let batch = if op == CmdType::Insert {
            m.batch_size().max(1)
        } else {
            1
        };
        Ok(Box::new(ExtModify(Rc::new(RefCell::new(Batch {
            m,
            batch,
            pending: Vec::new(),
        })))))
    }
}

/// A scan's wrapper state.
struct ExtScan(Box<dyn api::ForeignScan>);

impl ForeignScanState for ExtScan {
    fn iterate(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        Ok(host_result(self.0.iterate(&ExtCx::exec(cx)))?.map(row))
    }

    fn ctid(&self) -> Option<types::Datum> {
        self.0.ctid().map(ext::host::host_datum)
    }

    fn end(&mut self, cx: &ExecCx) -> Result<()> {
        host_result(self.0.end(&ExtCx::exec(cx)))
    }
}

/// A result relation's wrapper state, and the INSERT rows it holds for a
/// batch (`ri_Slots`).
pub(crate) struct Batch {
    m: Box<dyn api::ForeignModify>,
    batch: usize,
    pending: Vec<Vec<Option<ext::Datum>>>,
}

impl Batch {
    /// `ExecBatchInsert`.
    fn flush(&mut self, cx: &ExecCx) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let rows = std::mem::take(&mut self.pending);
        host_result(self.m.insert_batch(&ExtCx::exec(cx), &rows))
    }
}

struct ExtModify(Rc<RefCell<Batch>>);

impl ForeignModifyState for ExtModify {
    fn exec(
        &mut self,
        cx: &ExecCx,
        op: CmdType,
        ctid: Option<&types::Datum>,
        r: &Row,
    ) -> Result<Option<Row>> {
        let ecx = ExtCx::exec(cx);
        let mut b = self.0.borrow_mut();
        let values = opt_datums(r);
        let junk = [ctid.map(ext::host::datum)];
        let out = match op {
            CmdType::Insert if b.batch > 1 => {
                b.pending.push(values);
                if b.pending.len() >= b.batch {
                    b.flush(cx)?;
                } else if let Some(env) = cx.io.env {
                    // ExecPendingInserts flushes it before a row trigger
                    let me = Rc::downgrade(&self.0);
                    let mut list = env.session.fdw_pending.borrow_mut();
                    if !list.iter().any(|w| w.ptr_eq(&me)) {
                        list.push(me);
                    }
                }
                return Ok(Some(r.clone()));
            }
            CmdType::Insert => b.m.insert(&ecx, &values),
            CmdType::Update => b.m.update(&ecx, &junk, &values),
            _ => b.m.delete(&ecx, &junk),
        };
        // (a delete's empty row: the scan's)
        Ok(
            host_result(out)?.map(|v| match v.is_empty() && !r.is_empty() {
                true => r.clone(),
                false => row(v),
            }),
        )
    }

    fn batched(&self) -> bool {
        self.0.borrow().batch > 1
    }

    fn ctid(&self) -> Option<types::Datum> {
        self.0.borrow().m.ctid().map(ext::host::host_datum)
    }

    fn end(&mut self, cx: &ExecCx) -> Result<()> {
        let mut b = self.0.borrow_mut();
        b.flush(cx)?;
        host_result(b.m.end(&ExtCx::exec(cx)))
    }
}

/// `ExecPendingInserts`: send the rows batches are holding, so a BEFORE
/// ROW trigger sees them.
pub(crate) fn flush_pending(cx: &ExecCx) -> Result<()> {
    let Some(env) = cx.io.env else {
        return Ok(());
    };
    let list = std::mem::take(&mut *env.session.fdw_pending.borrow_mut());
    for w in list {
        if let Some(b) = w.upgrade()
            && let Ok(mut b) = b.try_borrow_mut()
        {
            b.flush(cx)?;
        }
    }
    Ok(())
}

// --- the COPY FROM reader of the extension API (`ext::Cx::copy_from` & co) ---

/// An open reader and what its errors and end need.
pub(crate) struct HostCopy {
    rd: crate::copy::CopyReader<'static>,
    source: String,
}

fn copy_def(o: &api::CopyOption) -> parser::ast::DefElem {
    use parser::ast::Node;
    let (name, arg) = match o {
        api::CopyOption::Value(n, v) => (n, Node::String(v.clone())),
        api::CopyOption::List(n, l) => (
            n,
            Node::List(l.iter().map(|c| Node::String(c.clone())).collect()),
        ),
    };
    parser::ast::DefElem {
        defnamespace: None,
        defname: name.clone(),
        arg: Some(arg),
        defaction: Default::default(),
        location: -1,
    }
}

/// `ProcessCopyOptions(NULL, NULL, true, options)`.
pub(crate) fn check_copy_options(options: &[api::CopyOption]) -> ext::Result<()> {
    let defs: Vec<_> = options.iter().map(copy_def).collect();
    result(crate::copy::check_copy_from_options(&defs))
}

/// `BeginCopyFrom` for a wrapper.
pub(crate) fn copy_from(
    cx: &ExecCx,
    relid: Oid,
    source: &api::CopySource,
    options: &[api::CopyOption],
) -> Result<api::CopyFrom> {
    let (name, program) = match source {
        api::CopySource::File(f) => (f, false),
        api::CopySource::Program(p) => (p, true),
    };
    let defs: Vec<_> = options.iter().map(copy_def).collect();
    let rd = crate::copy::begin_copy_from(cx, relid, name, program, &defs)?;
    Ok(api::CopyFrom::new(Box::new(HostCopy {
        rd,
        source: name.clone(),
    })))
}

fn host_copy(rd: &mut api::CopyFrom) -> Result<&mut HostCopy> {
    (rd.host().downcast_mut::<HostCopy>()).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "COPY reader is not from this server"
        )
    })
}

/// An error while reading gets the line's context (`CopyFromErrorCallback`).
fn with_context(mut e: errors::PgError, rd: &crate::copy::CopyReader) -> errors::PgError {
    if e.context.is_none() && e.code != sqlstate::QUERY_CANCELED {
        e.context = Some(rd.context());
    }
    e
}

/// `NextCopyFrom`.
pub(crate) fn copy_from_next(cx: &ExecCx, rd: &mut api::CopyFrom) -> Result<api::CopyNext> {
    use crate::copy::Next;
    let h = host_copy(rd)?;
    cx.check_cancel()?;
    let r = h.rd.next(cx);
    cx.notices.borrow_mut().append(&mut h.rd.notices);
    Ok(match r.map_err(|e| with_context(e, &h.rd))? {
        Next::Row(r) => api::CopyNext::Row(opt_datums(&r)),
        Next::Skipped => api::CopyNext::Skipped,
        Next::Eof => api::CopyNext::Eof,
    })
}

pub(crate) fn copy_from_check_reject_limit(rd: &mut api::CopyFrom) -> Result<()> {
    let h = host_copy(rd)?;
    h.rd.check_reject_limit()
        .map_err(|e| with_context(e, &h.rd))
}

/// `EndCopyFrom`.
pub(crate) fn copy_from_end(cx: &ExecCx, mut rd: api::CopyFrom) -> Result<()> {
    let h = host_copy(&mut rd)?;
    cx.notices.borrow_mut().append(&mut h.rd.notices);
    if let Some(n) = h.rd.end(&h.source)? {
        cx.notices.borrow_mut().push(n);
    }
    Ok(())
}
