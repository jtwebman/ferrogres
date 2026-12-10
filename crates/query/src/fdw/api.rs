//! Wrappers on the extension API ([`ext::fdw`]): [`ExtRoutine`] is the
//! host's [`FdwRoutine`] over an extension's [`ext::fdw::Fdw`], turning
//! catalog rows, expressions and values into the API's views and back.
//! The callbacks it doesn't forward (modify, join and upper pushdown) keep
//! the trait's defaults, so such a table is not a result relation yet.

use super::{FdwRoutine, ForeignRel, ForeignScanState, RelSize};
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::funccmds::ExtCx;
use crate::nodes::{Expr, ForeignScan};
use crate::plan::cost::{Params, QualCost};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use ext::fdw as api;
use ext::host::{host_result, opt_datums, result};
use storage::Oid;

#[derive(Clone, Copy)]
pub(crate) struct ExtRoutine(pub &'static dyn api::Fdw);

fn options(items: Option<&[String]>) -> api::Options {
    api::parse_options(items.unwrap_or_default().iter().map(String::as_str))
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
            })
            .collect(),
        options: options(ft.ftoptions.as_deref()),
        server: api::Server {
            oid: srv.oid,
            name: srv.srvname.clone(),
            server_type: srv.srvtype.clone(),
            version: srv.srvversion.clone(),
            options: options(srv.srvoptions.as_deref()),
        },
        wrapper: api::Wrapper {
            oid: fdw.oid,
            name: fdw.fdwname.clone(),
            options: options(fdw.fdwoptions.as_deref()),
        },
        relpages: rel.relpages.max(0) as u32,
        reltuples: rel.reltuples as f64,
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

/// The API's view of expression `e`.
pub(crate) fn expr(e: &Expr) -> api::Expr {
    use crate::nodes::{OpKind, ParamKind};
    use parser::ast::{BoolExprType, NullTestType};
    let all = |args: &[Expr]| args.iter().map(expr).collect();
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
        Expr::Op(o) if o.kind == OpKind::Op => api::Expr::Op {
            opno: o.opno,
            funcid: o.opfuncid,
            result: o.opresulttype,
            collation: o.opcollid,
            input_collation: o.inputcollid,
            args: all(&o.args),
        },
        Expr::Func(f) => api::Expr::Func {
            funcid: f.funcid,
            result: f.funcresulttype,
            collation: f.funccollid,
            input_collation: f.inputcollid,
            variadic: f.funcvariadic,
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
        Expr::NullTest(n) if !n.argisrow => api::Expr::NullTest {
            arg: Box::new(expr(&n.arg)),
            is_null: n.nulltesttype == NullTestType::IsNull,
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
        },
        _ => api::Expr::Other {
            typid: e.typ(),
            vars: e.vars().into_iter().map(var).collect(),
        },
    }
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

fn row(r: Vec<Option<ext::Datum>>) -> Row {
    ext::host::host_opt_datums(r)
}

fn rel_view<'a>(t: &'a api::ForeignTable, rel: &'a ForeignRel) -> api::ForeignRel<'a> {
    api::ForeignRel {
        table: t,
        attrs: rel.cols,
        width: rel.width,
        for_update: !rel.lock.is_empty(),
    }
}

impl FdwRoutine for ExtRoutine {
    fn get_rel_size(&self, rel: &ForeignRel) -> RelSize {
        // (estimates can't fail here: a wrapper error gives none)
        let size = table(rel.cat, rel.relid).ok().and_then(|t| {
            (self.0)
                .get_rel_size(&ExtCx::new(None), &rel_view(&t, rel))
                .ok()
        });
        let s = size.unwrap_or_default();
        RelSize {
            tuples: s.tuples,
            pages: s.pages,
        }
    }

    fn get_paths(
        &self,
        rel: &ForeignRel,
        size: &RelSize,
        restrict: QualCost,
        rows: f64,
        _retrieved: f64,
        cp: &Params,
        _scan: &ForeignScan,
    ) -> Vec<super::ForeignPath> {
        let Ok(t) = table(rel.cat, rel.relid) else {
            return Vec::new();
        };
        let size = api::RelSize {
            tuples: size.tuples,
            pages: size.pages,
        };
        let p = api::PathCx {
            size: &size,
            rows,
            restrict_cost: api::QualCost {
                startup: restrict.startup,
                per_tuple: restrict.per_tuple,
            },
            costs: cost_params(cp),
        };
        let paths = (self.0).get_paths(&ExtCx::new(None), &rel_view(&t, rel), &p);
        (paths.unwrap_or_default().into_iter())
            .map(|p| super::ForeignPath {
                startup: p.startup_cost,
                total: p.total_cost,
                rows: p.rows.map(|r| (r, p.width.unwrap_or(rel.width))),
            })
            .collect()
    }

    fn get_plan(
        &self,
        rel: &ForeignRel,
        quals: Vec<Expr>,
    ) -> Result<(Vec<Expr>, Vec<String>, Vec<Expr>)> {
        let t = table(rel.cat, rel.relid)?;
        let views: Vec<api::Expr> = quals.iter().map(expr).collect();
        let plan =
            host_result(
                self.0
                    .get_plan(&ExtCx::new(None), &rel_view(&t, rel), None, &views),
            )?;
        if !plan.exprs.is_empty() {
            // ponytail: fdw_exprs need the views turned back into
            // expressions; postgres_fdw's move (P8-3c2) adds it.
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "fdw_exprs are not supported for foreign-data wrappers on the extension API"
            ));
        }
        let local = (plan.local_quals.iter())
            .filter_map(|&i| quals.get(i).cloned())
            .collect();
        Ok((local, plan.private, Vec::new()))
    }

    fn begin_scan(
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
        };
        let state = host_result(self.0.begin_scan(&ExtCx::exec(cx), &desc))?;
        Ok(Box::new(ExtScan(state)))
    }

    fn explain_scan(
        &self,
        _cat: &CatalogSnapshot,
        _relid: Oid,
        _scan: &ForeignScan,
        _costs: bool,
        _verbose: bool,
        _names: &dyn Fn(usize) -> (Oid, String),
        _out: &mut crate::explain::format::Out,
    ) {
        // EXPLAIN calls [`explain_scan`] (it has the ExplainState)
    }

    fn analyze_table(&self, cat: &CatalogSnapshot, relid: Oid) -> Result<Option<u32>> {
        host_result(self.0.analyze(&ExtCx::new(None), &table(cat, relid)?))
    }

    fn analyze_pages(&self, cx: &ExecCx, relid: Oid) -> Result<Option<u32>> {
        host_result(self.0.analyze(&ExtCx::exec(cx), &table(cx.io.cat, relid)?))
    }

    fn acquire_sample_rows(
        &self,
        cx: &ExecCx,
        relid: Oid,
        targrows: usize,
    ) -> Result<(Vec<Row>, f64)> {
        let t = table(cx.io.cat, relid)?;
        let s = host_result(self.0.acquire_sample_rows(&ExtCx::exec(cx), &t, targrows))?;
        Ok((s.rows.into_iter().map(row).collect(), s.total_rows))
    }

    fn import_schema(
        &self,
        cx: &ExecCx,
        stmt: &parser::ast::ImportForeignSchemaStmt,
        serverid: Oid,
    ) -> Option<Result<Vec<String>>> {
        use parser::ast::ImportForeignSchemaType as T;
        let srv = cx.io.cat.server_by_oid(serverid)?;
        let server = api::Server {
            oid: srv.oid,
            name: srv.srvname.clone(),
            server_type: srv.srvtype.clone(),
            version: srv.srvversion.clone(),
            options: options(srv.srvoptions.as_deref()),
        };
        let tables: Vec<String> = stmt.table_list.iter().map(|r| r.relname.clone()).collect();
        let opts: api::Options = (stmt.options.iter())
            .map(|d| (d.defname.clone(), crate::foreigncmds::def_string(d)))
            .collect();
        let s = api::ImportSchema {
            server: &server,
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
}

/// `ExplainForeignScan` of a wrapper on the extension API.
pub(crate) fn explain_scan(
    f: &'static dyn api::Fdw,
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
    };
    host_result(f.explain_scan(cx, &desc, es))
}

/// A scan's wrapper state.
struct ExtScan(Box<dyn api::ForeignScan>);

impl ForeignScanState for ExtScan {
    fn iterate(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        Ok(host_result(self.0.iterate(&ExtCx::exec(cx)))?.map(row))
    }

    fn end(&mut self, cx: &ExecCx) -> Result<()> {
        host_result(self.0.end(&ExtCx::exec(cx)))
    }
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
