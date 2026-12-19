//! EXPLAIN (src/backend/commands/explain.c, explain_state.c): plan trees
//! printed in text, XML, JSON or YAML, with the cost model's estimates
//! ([`crate::plan::cost`]).
//!
//! Our plans have shapes stock's setrefs.c would simplify; EXPLAIN shows
//! them as stock would: a projection `Result` over a node that can
//! project is folded into that node (its quals become the node's Filter,
//! or Join Filter of an inner join), and a Subquery Scan without quals is
//! replaced by its subquery's plan (`trivial_subqueryscan`).
//!
//! EXPLAIN ANALYZE runs the statement with per-node counters
//! ([`crate::exec::instr`]); BUFFERS/WAL/IO print nothing.
//!
//! ponytail: no SETTINGS/GENERIC_PLAN output, no window frame clauses, no
//! "hashed SubPlan".

mod deparse;
mod hooks;
pub(crate) use deparse::member_rti;
pub(crate) use hooks::{plan_tree, query_explain};
pub mod format;

use crate::exec::instr::{Extra, Instr, Instrumentation};
use crate::exec::typeio::IoCx;
use crate::nodes::*;
use crate::plan::Planned;
use crate::plan::cost::{self, Est, Params, QualCost, clamp_row_est};
use crate::plan::{HashMap, HashSet};
use crate::utility::UtilityResult;
use crate::{Column, QueryCtx};
use catalog::{CatalogSnapshot, SearchPath};
pub(crate) use deparse::same_level_children;
use deparse::{out_col, result_col};
use errors::{Result, error, sqlstate};
use format::{Format, Out};
use parser::ast::{DefElem, ExplainStmt, JoinType, Node, RawStmt};
use std::cell::RefCell;
use std::collections::BTreeSet;

/// The options of an `ExplainState`.
#[derive(Clone, Debug)]
pub struct Opts {
    pub analyze: bool,
    pub verbose: bool,
    pub costs: bool,
    pub buffers: bool,
    pub wal: bool,
    pub settings: bool,
    pub generic: bool,
    pub timing: bool,
    pub summary: bool,
    pub memory: bool,
    pub serialize: bool,
    pub serialize_binary: bool,
    pub io: bool,
    pub format: Format,
    /// The extension options (`ApplyExtensionExplainOption`), all Boolean.
    pub ext: Vec<(String, bool)>,
}

impl Opts {
    /// An extension option's value (false: not given).
    pub fn ext_option(&self, name: &str) -> bool {
        self.ext.iter().any(|(n, v)| n == name && *v)
    }

    pub fn set_ext_option(&mut self, name: &str, on: bool) {
        self.ext.retain(|(n, _)| n != name);
        self.ext.push((name.to_string(), on));
    }
}

/// define.c `defGetString`.
/// A scan of a transition table: the planner's FunctionScan whose call is
/// the table's name (`NamedTuplestoreScan` upstream).
fn is_enr_scan(p: &Plan) -> bool {
    matches!(p, Plan::FunctionScan { functions, .. }
        if matches!(functions.as_slice(), [f]
            if matches!(&f.funcexpr, Expr::Const(c) if c.consttype == 25) && !f.coldefs.is_empty()))
}

fn def_string(d: &DefElem) -> Result<String> {
    Ok(match &d.arg {
        None => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires a parameter", &d.defname
            ));
        }
        Some(Node::Integer(i)) => i.to_string(),
        Some(Node::Float(s) | Node::String(s)) => s.clone(),
        Some(Node::Boolean(b)) => b.to_string(),
        Some(_) => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unrecognized node type in option \"%s\"", &d.defname
            ));
        }
    })
}

/// define.c `defGetBoolean`.
fn def_bool(d: &DefElem) -> Result<bool> {
    match &d.arg {
        None => return Ok(true),
        Some(Node::Integer(0)) => return Ok(false),
        Some(Node::Integer(1)) => return Ok(true),
        Some(Node::Integer(_)) => {}
        Some(_) => match def_string(d)?.to_ascii_lowercase().as_str() {
            "true" | "on" => return Ok(true),
            "false" | "off" => return Ok(false),
            _ => {}
        },
    }
    Err(error!(
        sqlstate::SYNTAX_ERROR,
        "%s requires a Boolean value", &d.defname
    ))
}

/// `ParseExplainOptionList`.
pub fn options(sql: &str, list: &[DefElem], g: &guc::Guc, libs: &ext::Libraries) -> Result<Opts> {
    let pos = |e: errors::PgError, loc: i32| {
        if loc >= 0 {
            e.position(parser::char_position(sql, loc as usize))
        } else {
            e
        }
    };
    let mut o = Opts {
        analyze: false,
        verbose: false,
        costs: true,
        buffers: false,
        wal: false,
        settings: false,
        generic: false,
        timing: false,
        summary: false,
        memory: false,
        serialize: false,
        serialize_binary: false,
        io: false,
        format: Format::Text,
        ext: Vec::new(),
    };
    let (mut timing, mut buffers, mut summary) = (None, None, None);
    for d in list {
        let bad_value = |p: &str| {
            pos(
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized value for %s option \"%s\": \"%s\"", "EXPLAIN", &d.defname, p
                ),
                d.location,
            )
        };
        match d.defname.as_str() {
            "analyze" => o.analyze = def_bool(d)?,
            "verbose" => o.verbose = def_bool(d)?,
            "costs" => o.costs = def_bool(d)?,
            "buffers" => buffers = Some(def_bool(d)?),
            "wal" => o.wal = def_bool(d)?,
            "settings" => o.settings = def_bool(d)?,
            "generic_plan" => o.generic = def_bool(d)?,
            "timing" => timing = Some(def_bool(d)?),
            "summary" => summary = Some(def_bool(d)?),
            "memory" => o.memory = def_bool(d)?,
            "io" => o.io = def_bool(d)?,
            "serialize" => {
                o.serialize = match &d.arg {
                    None => true,
                    Some(_) => match def_string(d)?.as_str() {
                        "off" | "none" => false,
                        "text" => true,
                        "binary" => {
                            o.serialize_binary = true;
                            true
                        }
                        p => return Err(bad_value(p)),
                    },
                }
            }
            "format" => {
                o.format = match def_string(d)?.as_str() {
                    "text" => Format::Text,
                    "xml" => Format::Xml,
                    "json" => Format::Json,
                    "yaml" => Format::Yaml,
                    p => return Err(bad_value(p)),
                }
            }
            // ApplyExtensionExplainOption
            name if crate::modules::explain_option(libs, g, name) => {
                o.set_ext_option(name, def_bool(d)?)
            }
            _ => {
                return Err(pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized %s option \"%s\"", "EXPLAIN", &d.defname
                    ),
                    d.location,
                ));
            }
        }
    }
    let requires = |what: &str| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "EXPLAIN option %s requires ANALYZE", what
        )
    };
    if o.wal && !o.analyze {
        return Err(requires("WAL"));
    }
    o.timing = timing.unwrap_or(o.analyze);
    o.buffers = buffers.unwrap_or(o.analyze);
    if o.timing && !o.analyze {
        return Err(requires("TIMING"));
    }
    if o.io && !o.analyze {
        return Err(requires("IO"));
    }
    if o.serialize && !o.analyze {
        return Err(requires("SERIALIZE"));
    }
    if o.generic && o.analyze {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "%s options %s and %s cannot be used together", "EXPLAIN", "ANALYZE", "GENERIC_PLAN"
        ));
    }
    o.summary = summary.unwrap_or(o.analyze);
    Ok(o)
}

/// Planning's catalog buffer hits, which the in-memory catalog hides: the
/// first time a session plans a relation stock reads its pg_class,
/// pg_attribute and pg_index rows (and the first plan of a session warms the
/// syscaches); later plans of it hit the caches and touch nothing.
// ponytail: fixed per-relation counts (stock's vary with syscache state and
// stats); shape only, refine if a test needs the numbers.
fn plan_buffer_model(ctx: &QueryCtx, q: &Query) {
    let mut seen = ctx.session.explain_planned.borrow_mut();
    let mut hits = if seen.is_empty() { 8 } else { 0 };
    let mut stack = vec![q];
    while let Some(q) = stack.pop() {
        for rte in &q.rtable {
            match &rte.kind {
                crate::nodes::RteKind::Relation { relid, .. } if seen.insert(*relid) => {
                    hits += 10 + 4 * ctx.catalog.indexes_of(*relid).count() as i64;
                }
                crate::nodes::RteKind::Subquery(sq) => stack.push(sq),
                _ => {}
            }
        }
    }
    ctx.session.stats.borrow_mut().io_hits += hits;
}

/// Whether `show_buffer_usage` prints anything (`peek_buffer_usage`).
fn peek_buffer_usage(out: &Out, u: (i64, i64), t: (i64, i64)) -> bool {
    out.format != Format::Text || u.0 > 0 || u.1 > 0 || t.0 > 0 || t.1 > 0
}

/// `show_buffer_usage` of shared hits and reads (see [`Instr::blocks`]).
// matches src/backend/commands/explain.c show_buffer_usage
fn show_buffer_usage(out: &mut Out, u: (i64, i64), t: (i64, i64), io_timing: bool) {
    if out.format == Format::Text {
        let shared = u.0 > 0 || u.1 > 0;
        if shared || t.0 > 0 || t.1 > 0 {
            out.indent_text();
            out.buf.push_str("Buffers:");
            if shared {
                out.buf.push_str(" shared");
                if u.0 > 0 {
                    out.buf.push_str(&format!(" hit={}", u.0));
                }
                if u.1 > 0 {
                    out.buf.push_str(&format!(" read={}", u.1));
                }
            }
            if t.0 > 0 || t.1 > 0 {
                out.buf.push_str(if shared { ", temp" } else { " temp" });
                if t.0 > 0 {
                    out.buf.push_str(&format!(" read={}", t.0));
                }
                if t.1 > 0 {
                    out.buf.push_str(&format!(" written={}", t.1));
                }
            }
            out.buf.push('\n');
        }
        return;
    }
    out.integer("Shared Hit Blocks", None, u.0);
    out.integer("Shared Read Blocks", None, u.1);
    for (l, v) in [
        ("Shared Dirtied Blocks", 0),
        ("Shared Written Blocks", 0),
        ("Local Hit Blocks", 0),
        ("Local Read Blocks", 0),
        ("Local Dirtied Blocks", 0),
        ("Local Written Blocks", 0),
        ("Temp Read Blocks", t.0),
        ("Temp Written Blocks", t.1),
    ] {
        out.integer(l, None, v);
    }
    if io_timing {
        for l in [
            "Shared I/O Read Time",
            "Shared I/O Write Time",
            "Local I/O Read Time",
            "Local I/O Write Time",
            "Temp I/O Read Time",
            "Temp I/O Write Time",
        ] {
            out.float(l, Some("ms"), 0.0, 3);
        }
    }
}

/// `show_wal_usage` of [`Instr::wal`] (no WAL buffers, so none full).
// matches src/backend/commands/explain.c show_wal_usage
fn show_wal_usage(out: &mut Out, [records, fpi, bytes, fpi_bytes]: [i64; 4]) {
    if out.format == Format::Text {
        if records > 0 || fpi > 0 || bytes > 0 || fpi_bytes > 0 {
            out.indent_text();
            out.buf.push_str("WAL:");
            for (n, v) in [
                ("records", records),
                ("fpi", fpi),
                ("bytes", bytes),
                ("fpi bytes", fpi_bytes),
            ] {
                if v > 0 {
                    out.buf.push_str(&format!(" {n}={v}"));
                }
            }
            out.buf.push('\n');
        }
        return;
    }
    out.integer("WAL Records", None, records);
    out.integer("WAL FPI", None, fpi);
    out.integer("WAL Bytes", None, bytes);
    out.integer("WAL FPI Bytes", None, fpi_bytes);
    out.integer("WAL Buffers Full", None, 0);
}

/// `show_scan_io_usage` / `print_io_usage`.
// ponytail: there is no read stream; every block fetched counts as one
// prefetch at distance 1 and each block read as a one-block I/O.
fn show_scan_io(out: &mut Out, (hits, reads): (i64, i64)) {
    let n = hits + reads;
    if n <= 0 {
        return;
    }
    if out.format == Format::Text {
        out.indent_text();
        out.buf.push_str("Prefetch: avg=1.00 max=1 capacity=1\n");
        if reads > 0 {
            out.indent_text();
            out.buf.push_str(&format!(
                "I/O: count={reads} waits=0 size=1.00 in-progress=0.00\n"
            ));
        }
        return;
    }
    out.float("Average Prefetch Distance", None, 1.0, 3);
    out.integer("Max Prefetch Distance", None, 1);
    out.integer("Prefetch Capacity", None, 1);
    out.integer("I/O Count", None, reads);
    out.integer("I/O Waits", None, 0);
    out.float(
        "Average I/O Size",
        None,
        if reads > 0 { 1.0 } else { 0.0 },
        3,
    );
    out.float("Average I/Os In Progress", None, 0.0, 3);
}

/// `ExplainQuery`: the plan of `stmt.query` as rows of `QUERY PLAN`.
pub fn explain(sql: &str, stmt: &ExplainStmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let opts = options(
        sql,
        &stmt.options,
        &ctx.guc.guc(),
        &ctx.catalog.rows.libraries,
    )?;
    let start = std::time::Instant::now();
    let blocks = || {
        let l = ctx.session.stats.borrow();
        (l.io_hits, l.io_reads)
    };
    let plan_b0 = blocks();
    // EXPLAIN [ANALYZE] CREATE TABLE AS / CREATE MATERIALIZED VIEW: the
    // plan of the query; ANALYZE then also creates the relation.
    // ponytail: the query runs twice with ANALYZE (instrumented, then
    // for the relation's rows); fine unless it has side effects.
    // (the INTO clause, IF NOT EXISTS); SELECT INTO is the same with the
    // INTO stripped from the query.
    let ctas = match &*stmt.query {
        parser::ast::Stmt::CreateTableAs(c) => Some((&c.into, c.if_not_exists)),
        q => crate::tablecmds::select_into(q).map(|i| (i, false)),
    };
    let stripped = crate::tablecmds::select_into(&stmt.query)
        .map(|_| crate::tablecmds::strip_into(&stmt.query));
    let mut notices = Vec::new();
    if let Some((into, if_not_exists)) = ctas {
        let cx = crate::analyze::Cx {
            cat: ctx.catalog,
            sp: ctx.search_path,
            dt: ctx.dt,
            sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        // CreateTableAsRelExists
        if crate::tablecmds::ctas_exists(&cx, ctx, &into.rel)? {
            if !if_not_exists {
                return Err(error!(
                    sqlstate::DUPLICATE_TABLE,
                    "relation \"%s\" already exists", &into.rel.relname
                ));
            }
            notices.push(errors::report!(
                Notice,
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists, skipping",
                &into.rel.relname
            ));
            return Ok(UtilityResult {
                tag: "EXPLAIN".into(),
                catalog: None,
                notices,
                rows: Some((vec![result_column(&opts)], Vec::new())),
            });
        }
    }
    let inner = match &*stmt.query {
        parser::ast::Stmt::CreateTableAs(c) => &*c.query,
        q => q,
    };
    let (prepared, ext) = if let parser::ast::Stmt::Execute(e) = inner {
        crate::preparecmds::plan_execute(sql, e, ctx)?
    } else {
        // EXPLAIN DECLARE: the cursor's plan, with a Materialize on top
        // if it must scroll and can't scan backward (`standard_planner`).
        let (query, scroll) = match &*stmt.query {
            parser::ast::Stmt::DeclareCursor(d) => {
                (&*d.query, d.options & parser::ast::CURSOR_OPT_SCROLL != 0)
            }
            _ => (stripped.as_ref().unwrap_or(inner), false),
        };
        if !crate::handles(query) {
            return Err(crate::analyze::not_supported("EXPLAIN of this statement"));
        }
        let raw = RawStmt {
            stmt: query.clone(),
            stmt_location: 0,
            stmt_len: 0,
        };
        let hooks = crate::EnrHooks(ctx.session);
        // GENERIC_PLAN: `$n` parameters get their types from context
        // (transformExplainStmt's variable-parameter hooks).
        // (a protocol portal's: the Parse's types, values for the executor)
        let (bound_pp, vals) = crate::utility::bound_params(ctx);
        let pp = if !bound_pp.types.borrow().is_empty() {
            Some(bound_pp)
        } else {
            opts.generic.then(|| crate::analyze::ParseParams {
                types: RefCell::new(Vec::new()),
                variable: true,
            })
        };
        // (planner hooks: planned for this EXPLAIN)
        ctx.session.planning_explain.set(true);
        let fast = matches!(&*stmt.query, parser::ast::Stmt::DeclareCursor(d)
            if d.options & parser::ast::CURSOR_OPT_FAST_PLAN != 0);
        ctx.session.planning_cursor.set(fast);
        let p = crate::prepare_full(sql, &raw, ctx, false, pp.as_ref(), None, Some(&hooks));
        ctx.session.planning_cursor.set(false);
        ctx.session.planning_explain.set(false);
        let mut p = p?;
        if scroll && !crate::portalcmds::supports_backward(&p.plan.plan) {
            let child = std::mem::replace(
                &mut p.plan.plan,
                Plan::Dummy {
                    layout: Vec::new(),
                    relids: Vec::new(),
                    upper: false,
                },
            );
            p.plan.plan = Plan::Material {
                child: Box::new(child),
                for_merge: false,
            };
        }
        (std::rc::Rc::new(p), vals)
    };
    let plan_ms = start.elapsed().as_secs_f64() * 1000.0;
    plan_buffer_model(ctx, &prepared.query);
    let plan_b1 = blocks();
    let plan_blocks = (
        (plan_b1.0 - plan_b0.0).max(0),
        (plan_b1.1 - plan_b0.1).max(0),
    );
    let io_timing = ctx.guc.guc().bool("track_io_timing");
    let params = Params::from_guc(&ctx.guc.guc());
    let mut ex = Ex::with_params(ctx, &prepared.plan, &opts, params, ext.clone());
    ex.enable = crate::plan::indxpath::Env::from_guc(ctx.xact.cluster(), &ctx.guc.guc()).enable;
    ex.hooks_disabled = ex.planner_disabled(&prepared);
    ex.result_relation = prepared.query.result_relation;
    ex.no_rtable = no_rtable(&prepared.query);
    let (mut exec_ms, mut bytes, mut ser_ms) = (0.0, 0u64, 0.0);
    let mut ser_blocks = (0i64, 0i64);
    // ExecutorStart checks permissions also for a plain EXPLAIN
    crate::aclchk::check(ctx, &prepared.perms)?;
    crate::fdw::check_result_rels(ctx.catalog, &prepared.plan.plan)?;
    // ExecutorStart_hook (also without ANALYZE: EXEC_FLAG_EXPLAIN_ONLY)
    let watch = crate::modules::executor_start(ctx, &prepared, &ext)?;
    if opts.analyze {
        let _nest = ctx.session.nest();
        // ExecutorStart..ExecutorFinish: really run the statement.
        let t = std::time::Instant::now();
        let mut cx = crate::exec_cx(&prepared, ctx);
        cx.ext_params = ext.clone();
        let mut ins = Instrumentation::new(opts.timing);
        ins.wal = opts.wal;
        cx.instr = Some(ins);
        cx.instrument_ctes()?;
        if ctas.is_some_and(|(i, _)| i.skip_data) {
            // WITH NO DATA: the plan is never run.
        } else if let Plan::ModifyTable { .. } = prepared.plan.plan {
            let w0 = cx.wal_usage();
            let (_, rows) = crate::exec::modify::run(&cx, &prepared.plan.plan)?;
            let n = rows.len() as f64;
            let key = crate::exec::instr::key(&prepared.plan.plan);
            cx.instr.as_ref().unwrap().with(key, |i| {
                i.nloops = 1.0;
                i.ntuples = n;
                cx.add_wal(w0, i);
            });
        } else {
            let mut node = crate::exec::init(&cx, &prepared.plan.plan)?;
            let cols = prepared.columns().unwrap_or_default();
            let mut ser = std::time::Duration::ZERO;
            while let Some(row) = node.next(&cx)? {
                cx.check_cancel()?;
                if opts.serialize {
                    // SERIALIZE: convert the row as the client would get it
                    let t = std::time::Instant::now();
                    let b0 = cx.blocks();
                    bytes += 6;
                    for (c, v) in cols.iter().zip(row) {
                        bytes += 4;
                        if let Some(d) = v {
                            bytes +=
                                crate::exec::typeio::output(&cx.io, c.type_oid, &d)?.len() as u64;
                        }
                    }
                    ser += t.elapsed();
                    let b1 = cx.blocks();
                    ser_blocks.0 += (b1.0 - b0.0).max(0);
                    ser_blocks.1 += (b1.1 - b0.1).max(0);
                }
            }
            ser_ms = ser.as_secs_f64() * 1000.0;
        }
        ex.stats = cx.instr.take().map(std::rc::Rc::new);
        // (the executor's: e.g. file_fdw's skipped rows)
        notices.extend(cx.notices.take());
        exec_ms = t.elapsed().as_secs_f64() * 1000.0;
    }
    if let Some(w) = watch {
        crate::modules::executor_end(ctx, &prepared, &ext, w, None, 0)?;
    }
    ex.out.begin();
    ex.out.open_group("Query", None, true);
    let top = prepared.plan.levels.len().saturating_sub(1);
    let node_start = ex.out.buf.len();
    ex.node(
        shown_root(&prepared.plan.plan),
        top,
        None,
        None,
        true,
        CP_EXACT_TLIST,
    );
    if opts.format == Format::Text && !opts.analyze {
        // ExplainQuery: every statement the rewriter made, ExplainSeparatePlans
        // (a blank line) between them.
        let r = &prepared.rules;
        if !r.before.is_empty() || !r.after.is_empty() || r.skip_main.is_some() {
            let mut parts: Vec<String> = Vec::new();
            let params = || Params::from_guc(&ctx.guc.guc());
            let one = |p: &Planned| {
                let mut x = Ex::with_params(ctx, p, &opts, params(), ext.clone());
                x.enable = ex.enable;
                x.out.begin();
                let top = p.levels.len().saturating_sub(1);
                x.node(shown_root(&p.plan), top, None, None, true, CP_EXACT_TLIST);
                x.out.end();
                std::mem::take(&mut x.out.buf)
            };
            for (_, p) in &r.before {
                parts.push(one(p));
            }
            if r.skip_main.is_none() {
                parts.push(ex.out.buf.split_off(node_start));
            }
            for (_, p) in &r.after {
                parts.push(one(p));
            }
            ex.out.buf.truncate(node_start);
            ex.out.buf.push_str(&parts.join("\n"));
        }
    }
    if opts.settings {
        print_settings(&mut ex.out, &ctx.guc.guc());
    }
    if let Some(e) = ex.hook_error.take() {
        return Err(e);
    }
    // ExplainPrintPlan: the query id (compute_query_id = on only; `auto`
    // needs a module that asks for it and `regress` hides it).
    if opts.verbose
        && prepared.query_id != 0
        && ctx
            .guc
            .guc()
            .show_opt("compute_query_id")
            .is_none_or(|v| v != "regress")
    {
        ex.out.integer("Query Identifier", None, prepared.query_id);
    }
    // Planning: buffer and/or memory usage
    let plan_bufs = opts.buffers && peek_buffer_usage(&ex.out, plan_blocks, (0, 0));
    if plan_bufs || opts.memory {
        ex.out.open_group("Planning", Some("Planning"), true);
        let text = ex.out.format == Format::Text;
        if text {
            ex.out.indent_text();
            ex.out.buf.push_str("Planning:\n");
            ex.out.indent += 1;
        }
        if opts.buffers {
            show_buffer_usage(&mut ex.out, plan_blocks, (0, 0), io_timing);
        }
        if opts.memory {
            // ponytail: no memory contexts; plausible fixed sizes
            if text {
                ex.out.indent_text();
                ex.out.buf.push_str("Memory: used=64kB  allocated=128kB\n");
            } else {
                ex.out.integer("Memory Used", Some("kB"), 64);
                ex.out.integer("Memory Allocated", Some("kB"), 128);
            }
        }
        if text {
            ex.out.indent -= 1;
        }
        ex.out.close_group("Planning", true);
    }
    if opts.summary {
        ex.out.float("Planning Time", Some("ms"), plan_ms, 3);
    }
    if opts.analyze {
        // ExplainPrintTriggers
        ex.triggers();
    }
    if opts.serialize {
        // ExplainPrintSerialize
        let fmt = if opts.serialize_binary {
            "binary"
        } else {
            "text"
        };
        let kb = bytes.div_ceil(1024);
        ex.out
            .open_group("Serialization", Some("Serialization"), true);
        if ex.out.format == Format::Text {
            ex.out.indent_text();
            let t = if opts.timing {
                format!("time={ser_ms:.3} ms  ")
            } else {
                String::new()
            };
            ex.out
                .buf
                .push_str(&format!("Serialization: {t}output={kb}kB  format={fmt}\n"));
            if opts.buffers && peek_buffer_usage(&ex.out, ser_blocks, (0, 0)) {
                ex.out.indent += 1;
                show_buffer_usage(&mut ex.out, ser_blocks, (0, 0), io_timing);
                ex.out.indent -= 1;
            }
        } else {
            if opts.timing {
                ex.out.float("Time", Some("ms"), ser_ms, 3);
            }
            ex.out.integer("Output Volume", Some("kB"), kb as i64);
            ex.out.text("Format", fmt);
            if opts.buffers {
                show_buffer_usage(&mut ex.out, ser_blocks, (0, 0), io_timing);
            }
        }
        ex.out.close_group("Serialization", true);
    }
    // explain_per_plan_hook of the loaded modules, in load order
    let hooks = crate::modules::explain_hooks(&ctx.catalog.rows.libraries, &ctx.guc.guc());
    ex.per_plan_hooks(&hooks, &prepared)?;
    if opts.summary && opts.analyze {
        ex.out.float("Execution Time", Some("ms"), exec_ms, 3);
    }
    ex.out.close_group("Query", true);
    ex.out.end();
    let text = std::mem::take(&mut ex.out.buf);
    let rows = if opts.format == Format::Text {
        text.lines().map(|l| vec![Some(l.to_string())]).collect()
    } else {
        vec![vec![Some(text)]]
    };
    let mut catalog = None;
    if opts.analyze && ctas.is_some() {
        let r = crate::utility::utility(sql, &stmt.query, ctx)?;
        catalog = r.catalog;
        notices = r.notices;
    }
    Ok(UtilityResult {
        tag: "EXPLAIN".into(),
        catalog,
        notices,
        rows: Some((vec![result_column(&opts)], rows)),
    })
}

/// ExplainPrintSettings.
fn print_settings(out: &mut Out, g: &guc::Guc) {
    let set = g.explain_options();
    if out.format != Format::Text {
        out.open_group("Settings", Some("Settings"), true);
        for (n, v) in &set {
            out.text(n, v);
        }
        out.close_group("Settings", true);
    } else if !set.is_empty() {
        let v: Vec<String> = set.iter().map(|(n, v)| format!("{n} = '{v}'")).collect();
        out.text("Settings", &v.join(", "));
    }
}

/// The statement's range table is empty: an INSERT without FROM gets an
/// RTE_RESULT (pg_overexplain).
fn no_rtable(q: &Query) -> bool {
    q.command_type == CmdType::Insert
        && q.jointree.fromlist.is_empty()
        && q.set_operations.is_none()
}

/// The plan nodes below `p`, across query levels.
/// `plan_is_disabled`: the node's own enable_* setting is off.
pub(crate) fn node_disabled(p: &Plan, en: &crate::plan::indxpath::Enable) -> bool {
    match p {
        Plan::SeqScan { fdw, .. } => fdw.is_none() && !en.seqscan,
        Plan::IndexScan { .. } => !en.indexscan,
        Plan::BitmapHeapScan { .. } => !en.bitmapscan,
        Plan::TidScan { .. } => !en.tidscan,
        // cost_incremental_sort: never disabled itself
        Plan::Sort { presorted: 0, .. } => !en.sort,
        Plan::NestLoop { .. } => !en.nestloop,
        Plan::HashJoin { .. } => !en.hashjoin,
        Plan::MergeJoin { .. } => !en.mergejoin,
        Plan::Material { .. } => !en.material,
        Plan::Memoize { .. } => !en.memoize,
        // cost_gather_merge (PGS_GATHER_MERGE)
        Plan::Gather { merge, .. } => !merge.is_empty() && !en.gathermerge,
        // cost_agg / create_setop_path
        Plan::Agg {
            hashed: Some(_), ..
        }
        | Plan::SetOp {
            hashed: Some(_), ..
        } => !en.hashagg,
        _ => false,
    }
}

/// The top node EXPLAIN shows: not a debug_parallel_query = regress
/// Gather (explain.c: an `invisible` Gather).
fn shown_root(p: &Plan) -> &Plan {
    match p {
        Plan::Gather {
            child,
            invisible: true,
            ..
        } => child,
        _ => p,
    }
}

pub(crate) fn plan_children(p: &Plan) -> Vec<&Plan> {
    match p {
        Plan::SubqueryScan { child, .. } => vec![child],
        _ => same_level_children(p).collect(),
    }
}

/// `ExplainResultDesc` of a parsed EXPLAIN (for Describe).
pub fn result_columns(
    sql: &str,
    stmt: &ExplainStmt,
    g: &guc::Guc,
    libs: &ext::Libraries,
) -> Result<Vec<Column>> {
    Ok(vec![result_column(&options(sql, &stmt.options, g, libs)?)])
}

/// `ExplainResultDesc`.
fn result_column(o: &Opts) -> Column {
    Column {
        name: "QUERY PLAN".into(),
        table_oid: 0,
        column: 0,
        type_oid: match o.format {
            Format::Xml => 142,
            Format::Json => 114,
            _ => types::typoid::TEXT,
        },
        type_size: -1,
        type_modifier: -1,
    }
}

/// Whether stock makes `sp` an InitPlan (uncorrelated, and not a
/// comparison with each subquery row).
pub(crate) fn is_init_plan(sp: &SubPlan) -> bool {
    sp.par_params.is_empty() && !matches!(sp.sub_link_type, SubLinkType::Any | SubLinkType::All)
}

/// An Append (whose tlist has Vars, not its children's Consts) on the
/// way from `from` down its first children to `to`.
fn through_append(from: &Plan, to: &Plan) -> bool {
    let mut p = from;
    while !std::ptr::eq(p, to) {
        if matches!(p, Plan::Append { .. }) {
            return true;
        }
        match plan_children(p).first() {
            Some(c) => p = c,
            None => return false,
        }
    }
    false
}

/// The SubPlans in `e` (and in their arguments and test expressions).
/// An InitPlan of a MIN/MAX aggregate (planagg.c), costed by its `Result`.
fn is_minmax_init_plan(sp: &SubPlan) -> bool {
    is_init_plan(sp) && sp.plan_name.starts_with(crate::plan::planagg::PLAN_NAME)
}

fn subplans<'e>(e: &'e Expr, out: &mut Vec<&'e SubPlan>) {
    if let Expr::SubPlan(sp) = e
        // a MULTIEXPR subplan is one node however many columns read it
        && !(sp.sub_link_type == SubLinkType::MultiExpr
            && out.iter().any(|o| o.plan_id == sp.plan_id))
    {
        // an index condition's: its recheck copy's choice (the scan
        // keys' aren't initialized for EXPLAIN alone, ExecInitIndexScan)
        out.push(sp.alt.as_deref().unwrap_or(sp));
    }
    for c in e.children() {
        subplans(c, out);
    }
}

/// The SubPlans of an index condition's scan keys (the copies whose
/// recheck alternatives [`subplans`] lists): ExecInitIndexScan builds them
/// after the recheck qual when the plan runs (EXPLAIN ANALYZE).
fn scan_key_subplans<'e>(e: &'e Expr, out: &mut Vec<&'e SubPlan>) {
    if let Expr::SubPlan(sp) = e
        && sp.alt.is_some()
        && !out.iter().any(|o| o.plan_id == sp.plan_id)
    {
        out.push(sp);
    }
    for c in e.children() {
        scan_key_subplans(c, out);
    }
}

/// The SubPlans of an Append's exec-time pruning steps (InitPlans are
/// their level's).
fn prune_subplans(p: &Plan) -> Vec<&SubPlan> {
    let mut out = Vec::new();
    if let Plan::Append { prune, .. } = p {
        for e in prune.iter().filter(|pr| pr.exec).flat_map(|pr| &pr.quals) {
            subplans(e, &mut out);
        }
    }
    out.retain(|sp| !is_init_plan(sp));
    out
}

/// createplan.c's `create_plan_recurse` flags: the plan node must return
/// exactly the path's target list, prefers a narrow one, must label
/// its sort/group columns.
const CP_EXACT_TLIST: u8 = 1;
const CP_SMALL_TLIST: u8 = 2;
const CP_LABEL_TLIST: u8 = 4;

/// A child node to show: plan, level, relationship, plan name, whether
/// it is its level's top node, and the flags it was planned with.
type Kid<'a> = (&'a Plan, usize, &'static str, Option<String>, bool, u8);

/// An expression with the node (and level) it is evaluated over.
type At<'a> = (&'a Expr, &'a Plan, usize);

/// A plan node as EXPLAIN shows it (see the module doc).
struct Shown<'a> {
    /// The node as planned (before folding).
    raw: &'a Plan,
    p: &'a Plan,
    lvl: usize,
    /// The target list of a projection folded into this node.
    proj: Option<(&'a [Expr], &'a Plan, usize)>,
    /// `proj` is a join's computing PlaceHolderVars: its columns.
    proj_layout: Option<&'a [(usize, i16)]>,
    /// Quals of projections folded into this node.
    quals: Vec<At<'a>>,
    /// The root of the query level a folded Subquery Scan led into.
    top: Option<&'a Plan>,
    /// The folded Subquery Scans of other query levels, with the level
    /// each is in.
    folded: Vec<(&'a Plan, usize)>,
    /// A folded Append's member: stock planned it with `CP_EXACT_TLIST`.
    /// The Append.
    exact: Option<&'a Plan>,
}

fn has_vars(e: &Expr) -> bool {
    e.has_vars() || {
        // an InitPlan's output is a Param (pseudoconstant)
        let mut sps = Vec::new();
        subplans(e, &mut sps);
        !sps.iter().all(|s| is_init_plan(s))
    }
}

/// A Result over an inheritance Append that stock keeps (an Append can't
/// project): unless it only passes the Append's columns through. Also
/// one computing over a UNION ALL subquery (stock's appendrel).
fn projects_append(tlist: &[Expr], qual: &[Expr], child: &Plan) -> bool {
    /// A UNION ALL subquery stock flattens into an appendrel.
    fn union_all(p: &Plan) -> bool {
        match p {
            Plan::SubqueryScan {
                qual,
                child,
                projects: false,
                ..
            } if qual.is_empty() => union_all(child),
            Plan::Result {
                tlist,
                qual,
                child: Some(c),
            } if qual.is_empty() && tlist.iter().all(|e| matches!(e, Expr::Var(_))) => union_all(c),
            p @ Plan::Append {
                apprelid: 0,
                children,
                ..
            } => !pw_join_append(p) && !children.iter().any(|c| matches!(c, Plan::Project { .. })),
            _ => false,
        }
    }
    if tlist.iter().any(|e| !matches!(e, Expr::Var(_))) && union_all(child) {
        return true;
    }
    let Plan::Append {
        apprelid,
        cols,
        exprs,
        ..
    } = child
    else {
        return false;
    };
    // (a Merge Append's computed keys pass through too)
    *apprelid > 0
        && !(qual.is_empty()
            && tlist.len() == cols.len() + exprs.len()
            && tlist[cols.len()..] == exprs[..]
            && tlist.iter().zip(cols).all(
                |(e, &a)| matches!(e, Expr::Var(v) if v.varno == *apprelid && v.varattno == a),
            ))
}

/// A partitionwise join's Append (its parent join's relations in `cols`):
/// its child joins projected to the parent's columns, or computing the
/// final target (`push_target`).
pub(super) fn pw_join_append(p: &Plan) -> bool {
    matches!(p, Plan::Append { apprelid: 0, relid: 0, cols, children, .. }
        if !cols.is_empty()
            && matches!(children.first(), Some(Plan::Project { .. } | Plan::Result { child: Some(_), .. })))
}

/// A projection over a ProjectSet that computes with its results needs its
/// own Result node (ProjectSet can't project, `is_projection_capable_path`).
fn computes_over_srf(tlist: &[Expr], c: &Plan) -> bool {
    fn over_srf(e: &Expr) -> bool {
        matches!(e, Expr::Var(v) if v.varno > WINDOW_VARNO && v.varno <= PROJSET_VARNO)
            || e.children().into_iter().any(over_srf)
    }
    matches!(c, Plan::ProjectSet { .. })
        && tlist
            .iter()
            .any(|e| !matches!(e, Expr::Var(_) | Expr::Const(_)) && over_srf(e))
}

/// A projection computing expressions over a node that can't project
/// (the final target over a Sort or Unique, `make_sort_input_target`)
/// stays its own Result (createplan.c `is_projection_capable_plan`).
fn computes_over_nonprojecting(tlist: &[Expr], c: &Plan) -> bool {
    matches!(
        c,
        Plan::Sort { .. }
            | Plan::Unique { .. }
            | Plan::Limit { .. }
            | Plan::LockRows { .. }
            | Plan::Material { .. }
    ) && (tlist.iter().any(|e| !matches!(e, Expr::Var(_))) || reorders_result(tlist, c))
}

/// A projection of a Sort's columns over a Result, not all of them in
/// order (createplan.c `tlist_same_exprs` fails: it stays a Result).
fn reorders_result(tlist: &[Expr], c: &Plan) -> bool {
    let layout = c.layout();
    matches!(pass_through_scan(c), Plan::Result { .. })
        && !(tlist.len() == layout.len()
            && tlist
                .iter()
                .zip(&layout)
                .all(|(e, &(n, a))| matches!(e, Expr::Var(v) if (v.varno, v.varattno) == (n, a))))
}

fn shown(p: &Plan, lvl: usize) -> Shown<'_> {
    shown_junk(p, lvl, false, false)
}

/// The node EXPLAIN shows for `p` ([`shown`]), mutably.
pub(crate) fn shown_mut(p: &mut Plan) -> &mut Plan {
    let target: *const Plan = shown(p, 0).p;
    let mut p = p;
    while !std::ptr::eq(&*p, target) {
        p = match p {
            Plan::Result { child: Some(c), .. }
            | Plan::SubqueryScan { child: c, .. }
            | Plan::Project { child: c, .. } => c,
            Plan::Append { children, .. } => &mut children[0],
            _ => unreachable!("shown descends through single children"),
        };
    }
    p
}

/// An Append child run asynchronously: the scan shown for it is marked
/// async-capable.
pub(crate) fn async_child(p: &Plan) -> bool {
    foreign_scan(shown(p, 0).p).is_some_and(|f| f.async_capable)
}

/// A foreign scan's wrapper part (a base relation's or a join's).
pub(crate) fn foreign_scan(p: &Plan) -> Option<&ForeignScan> {
    match p {
        Plan::SeqScan { fdw: Some(f), .. } | Plan::ForeignRel { fdw: f, .. } => Some(f),
        _ => None,
    }
}

/// Column `c` of a projection over a folded Subquery Scan of `sh`, when
/// it reads an aggregate of the subquery's: that target list entry
/// (setrefs.c removed the scan, so the parent's keys are its subquery's
/// columns, ruleutils.c naming an Aggref bare).
fn folded_col<'a>(sh: &Shown<'a>, c: deparse::Col<'a>) -> Option<deparse::Col<'a>> {
    let Expr::Var(v) = &*c.expr else { return None };
    let (
        Plan::SubqueryScan {
            scanrelid,
            child,
            level: Some(l),
            ..
        },
        _,
    ) = sh.folded.first()?
    else {
        return None;
    };
    let ok = v.varno == *scanrelid && v.varlevelsup == 0 && std::ptr::eq(c.ctx, sh.folded[0].0);
    let col = out_col(child, usize::try_from(v.varattno).ok()?.checked_sub(1)?, *l)?;
    // (only an aggregate: a grouping expression is a Var of the
    // aggregate's input there, parenthesized alike)
    let agg = match (&*col.expr, col.ctx) {
        (Expr::Var(a), Plan::Agg { group, .. }) => {
            a.varno == AGG_VARNO && a.varattno as usize > group.len()
        }
        _ => false,
    };
    (ok && agg).then_some(col)
}

/// [`shown`]; `junk`: a subquery scan at `p` whose parent takes a physical
/// target list is trivial though its subquery has resjunk columns
/// (plancat.c build_physical_tlist keeps them; setrefs.c
/// trivial_subqueryscan). `physical`: the parent takes a physical target
/// list, so a trivial subquery scan shows its subquery's target list.
fn shown_junk(mut p: &Plan, mut lvl: usize, junk: bool, physical: bool) -> Shown<'_> {
    let raw = p;
    let mut proj = None;
    let mut proj_layout = None;
    let mut quals = Vec::new();
    let mut top = None;
    let mut folded = Vec::new();
    let mut exact = None;
    loop {
        match p {
            Plan::Result {
                tlist,
                qual,
                child: Some(c),
            } if (qual.iter().all(has_vars) || matches!(**c, Plan::Agg { .. }))
                && !projects_append(tlist, qual, c)
                && !computes_over_srf(tlist, c)
                && !computes_over_nonprojecting(tlist, c) =>
            {
                proj.get_or_insert((&tlist[..], &**c, lvl));
                quals.extend(qual.iter().map(|q| (q, &**c, lvl)));
                p = c;
            }
            Plan::SubqueryScan {
                scanrelid,
                ncols,
                qual,
                child,
                level,
                projects,
                wholerow,
            } if qual.is_empty()
                && (!projects
                    || (junk
                        && !wholerow
                        && (std::ptr::eq(p, raw) || vars_of(proj, *scanrelid)))) =>
            {
                // a projection of just the scan's columns, in order, is
                // the subquery's own (set operation inputs: their
                // computed columns show as computed there)
                if let Some((t, _, _)) = proj
                    && t.len() == *ncols
                    && (t.iter().enumerate()).all(|(i, e)| {
                        matches!(e, Expr::Var(v) if v.varno == *scanrelid && v.varattno as usize == i + 1)
                    })
                {
                    proj = None;
                }
                if let Some(l) = level {
                    folded.push((p, lvl));
                    lvl = *l;
                    top = Some(&**child);
                    // a physical target list made the scan trivial
                    // (use_physical_tlist, trivial_subqueryscan): the
                    // subquery's target list is shown, not the one above
                    if physical {
                        proj = None;
                    }
                }
                p = child;
            }
            // a join computing PlaceHolderVars (over an appendrel: a
            // Result, as Append can't project)
            Plan::Project {
                tlist,
                layout,
                child,
            } if !projects_append(tlist, &[], child) && !matches!(**child, Plan::Sort { .. }) => {
                if proj.is_none() {
                    proj_layout = Some(&layout[..]);
                }
                proj.get_or_insert((&tlist[..], &**child, lvl));
                p = child;
            }
            // setrefs.c removes an Append of one partition.
            Plan::Append {
                apprelid,
                children,
                prune,
                ..
            } if *apprelid > 0 && children.len() == 1 && prune.is_empty() => {
                exact = Some(p);
                p = &children[0]
            }
            _ => break,
        }
    }
    Shown {
        raw,
        p,
        lvl,
        proj,
        proj_layout,
        quals,
        top,
        folded,
        exact,
    }
}

/// A projection of plain columns of relation `rti` (stock's scan would
/// return a physical tlist instead: use_physical_tlist).
fn vars_of(proj: Option<(&[Expr], &Plan, usize)>, rti: usize) -> bool {
    proj.is_some_and(|(t, _, _)| {
        t.iter().all(
            |e| matches!(e, Expr::Var(v) if v.varno == rti && v.varlevelsup == 0 && v.varattno > 0),
        )
    })
}

/// createplan.c `is_projection_capable_plan`, of the nodes a Sort's
/// input can be here: joins and scans.
fn projection_capable(p: &Plan) -> bool {
    matches!(
        p,
        Plan::NestLoop { .. }
            | Plan::HashJoin { .. }
            | Plan::MergeJoin { .. }
            | Plan::SeqScan { .. }
            | Plan::IndexScan { .. }
            | Plan::BitmapHeapScan { .. }
    )
}

/// matches createplan.c `is_projection_capable_plan` (an Incremental Sort
/// is not in its list).
fn can_project(p: &Plan) -> bool {
    !matches!(
        p,
        Plan::Hash { .. }
            | Plan::Material { .. }
            | Plan::Memoize { .. }
            | Plan::Sort { presorted: 0, .. }
            | Plan::Unique { .. }
            | Plan::SetOp { .. }
            | Plan::LockRows { .. }
            | Plan::Limit { .. }
            | Plan::ModifyTable { .. }
            | Plan::Append { .. }
            | Plan::RecursiveUnion { .. }
            | Plan::ProjectSet { .. }
    )
}

/// A Sort's computed keys are its input's columns (prepare_sort_from_pathkeys
/// adjusts a projection-capable input's tlist in place; a folded projection
/// counts as its child's). Else stock injects a Result computing them
/// (inject_projection_plan), [`Ex::injected_result`].
fn sort_computes_keys(child: &Plan) -> bool {
    match child {
        Plan::Project { child, .. } => can_project(child),
        c => virtual_member(c).is_some() || can_project(c),
    }
}

/// The Result computing a plain table's PlaceHolderVars over its scan
/// (`virtual_scan`'s one-member Append): stock's scan computing them,
/// which can project.
fn virtual_member(p: &Plan) -> Option<&Plan> {
    match p {
        Plan::Append {
            apprelid: 1..,
            relid: 0,
            children,
            ..
        } => match children.as_slice() {
            [r @ Plan::Result { child: Some(c), .. }] if projection_capable(c) => Some(r),
            _ => None,
        },
        _ => None,
    }
}

/// The inner side of hash clause `c` (`outer = inner`).
pub(crate) fn inner_key(c: &Expr) -> &Expr {
    match c {
        Expr::Op(o) if o.args.len() == 2 => &o.args[1],
        _ => c,
    }
}

/// The number of output columns of `p`.
/// The node under `p`'s nodes that return their child's columns as they
/// are.
fn pass_through_scan(mut p: &Plan) -> &Plan {
    loop {
        p = match p {
            Plan::Sort { child, exprs, .. } if exprs.is_empty() => child,
            Plan::Material { child, .. }
            | Plan::Memoize { child, .. }
            | Plan::Hash { child, .. } => child,
            _ => return p,
        }
    }
}

fn ncols(p: &Plan) -> usize {
    match p {
        Plan::Result { tlist, .. } => tlist.len(),
        Plan::Sort { child, .. }
        | Plan::Limit { child, .. }
        | Plan::LockRows { child, .. }
        | Plan::Unique { child, .. } => ncols(child),
        Plan::Append { children, .. } => children.first().map_or(0, ncols),
        Plan::SetOp { left, .. } => ncols(left),
        Plan::Agg { layout, child, .. } if layout.is_empty() => ncols(child),
        Plan::RecursiveUnion { nonrec, .. } => ncols(nonrec),
        _ => p.layout().len(),
    }
}

type Col = (usize, i16);

/// The column pairs inner join clauses under `p` equate.
fn join_equal_pairs(cat: &CatalogSnapshot, p: &Plan) -> Vec<(Col, Col)> {
    fn eqs(cat: &CatalogSnapshot, p: &Plan, out: &mut Vec<(Col, Col)>) {
        let clauses = match p {
            Plan::HashJoin {
                jointype: JoinType::Inner,
                hashclauses: a,
                joinqual: b,
                ..
            }
            | Plan::MergeJoin {
                jointype: JoinType::Inner,
                mergeclauses: a,
                joinqual: b,
                ..
            } => a.iter().chain(b).collect(),
            Plan::NestLoop {
                jointype: JoinType::Inner,
                joinqual,
                ..
            } => joinqual.iter().collect(),
            _ => Vec::new(),
        };
        for c in clauses {
            if let Expr::Op(o) = c
                && o.args.len() == 2
                && cat
                    .oper(o.opno)
                    .is_some_and(|op| op.oprcanmerge || op.oprcanhash)
                && let (Expr::Var(a), Expr::Var(b)) =
                    (cost::strip(&o.args[0]), cost::strip(&o.args[1]))
            {
                out.push(((a.varno, a.varattno), (b.varno, b.varattno)));
            }
        }
        for c in plan_children(p) {
            eqs(cat, c, out);
        }
    }
    let mut out = Vec::new();
    eqs(cat, p, &mut out);
    out
}

/// `a` and `b` are equal by `pairs` (transitively).
fn join_equal(pairs: &[(Col, Col)], a: Col, b: Col) -> bool {
    let mut seen = vec![a];
    let mut i = 0;
    while i < seen.len() {
        let x = seen[i];
        for &(l, r) in pairs {
            for (from, to) in [(l, r), (r, l)] {
                if from == x && !seen.contains(&to) {
                    seen.push(to);
                }
            }
        }
        i += 1;
    }
    seen.contains(&b)
}

/// Output column `i` of `p` is a Partial Agg's input column passed
/// through that is no grouping key (stock's partial grouping target has
/// the keys, the columns equal to one, and the states only:
/// `init_grouping_targets`' `get_expression_sortgroupref`).
fn partial_passthrough(cat: &CatalogSnapshot, p: &Plan, i: usize) -> bool {
    match p {
        Plan::Hash { child, .. }
        | Plan::Sort { child, .. }
        | Plan::Gather { child, .. }
        | Plan::Material { child, .. }
        | Plan::Memoize { child, .. } => partial_passthrough(cat, child, i),
        Plan::NestLoop { outer, inner, .. }
        | Plan::HashJoin { outer, inner, .. }
        | Plan::MergeJoin { outer, inner, .. } => {
            let n = outer.layout().len();
            if i < n {
                partial_passthrough(cat, outer, i)
            } else {
                partial_passthrough(cat, inner, i - n)
            }
        }
        Plan::Agg {
            split: AggSplit::Initial,
            group,
            aggs,
            layout,
            child,
            ..
        } => {
            if i >= layout.len() - aggs.len() || group.iter().any(|k| k.col == i) {
                return false;
            }
            let pairs = join_equal_pairs(cat, child);
            !(group.iter()).any(|k| join_equal(&pairs, layout[k.col], layout[i]))
        }
        _ => false,
    }
}

/// A costed table scan's (tuples, rows, relid).
type RelStat = (f64, f64, storage::Oid);

/// A subquery scan's level and per output column: what
/// [`subquery_col`] found and the column's width, if it has its Var's.
type SubqueryCols = (usize, Vec<(std::result::Result<Var, bool>, Option<i32>)>);

/// What estimation sees of output column `i` of the subquery plan `p` (at
/// `lvl`).
struct SubCol {
    /// `examine_simple_variable`: the plain Var of the subquery's level
    /// the column is, else whether the column is unique (the only
    /// DISTINCT or GROUP BY column). Set operations and grouping sets
    /// punt; DISTINCT and GROUP BY stop there.
    var: std::result::Result<Var, bool>,
    /// `set_subquery_size_estimates`: the Var whose width the column
    /// has (a plain Var of its target list, set operations aside).
    width_var: Option<Var>,
}

/// Whether query plan `p` groups, aggregates or is DISTINCT (an Agg or
/// Unique under its projections, sorts and limits).
fn groups_or_aggs(p: &Plan) -> bool {
    match p {
        Plan::Result { child: Some(c), .. }
        | Plan::Sort { child: c, .. }
        | Plan::Limit { child: c, .. }
        | Plan::LockRows { child: c, .. }
        | Plan::Material { child: c, .. }
        | Plan::WindowAgg { child: c, .. } => groups_or_aggs(c),
        Plan::Agg { .. } | Plan::Unique { .. } => true,
        _ => false,
    }
}

fn same_var(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Var(x), Expr::Var(y)) => (x.varno, x.varattno) == (y.varno, y.varattno),
        _ => a == b,
    }
}

fn subquery_col(p: &Plan, i: usize, lvl: usize, group_keys: Option<usize>) -> SubCol {
    let Some(mut col) = out_col(p, i, lvl) else {
        return SubCol {
            var: Err(false),
            width_var: None,
        };
    };
    // a column of the final projection over a sort-input target
    while let Expr::Var(v) = &*col.expr
        && v.varno == RESULT_VARNO
        && let Some(c) = result_col(col.ctx, v.varattno, lvl)
    {
        col = c;
    }
    let plain = |e: &Expr| match e {
        Expr::Var(v) if v.varlevelsup == 0 => Some(v.clone()),
        _ => None,
    };
    let is_key = |input: &Plan, keys: &[SortKey]| matches!(keys, [k] if out_col(input, k.col, lvl).is_some_and(|c| same_var(&c.expr, &col.expr)));
    let mut width_var = plain(&col.expr);
    let mut distinct = None;
    let mut n = p;
    let var = loop {
        n = match n {
            Plan::Result { child: Some(c), .. }
            | Plan::Sort { child: c, .. }
            | Plan::Limit { child: c, .. }
            | Plan::LockRows { child: c, .. }
            | Plan::Material { child: c, .. }
            | Plan::WindowAgg { child: c, .. }
            | Plan::ProjectSet { child: Some(c), .. } => c,
            Plan::Unique { keys, child } => {
                distinct.get_or_insert(is_key(child, keys));
                child
            }
            // a hashed DISTINCT
            Plan::Agg {
                group,
                layout,
                sets: None,
                child,
                ..
            } if layout.is_empty() => {
                distinct.get_or_insert(is_key(child, group));
                child
            }
            Plan::Agg {
                group,
                sets: None,
                child,
                ..
            } if !group.is_empty() => {
                let key = match &*col.expr {
                    Expr::Var(v) if v.varno == AGG_VARNO && v.varattno > 0 => {
                        Some(v.varattno as usize)
                    }
                    _ => None,
                };
                // the GROUP BY column's input
                if let Some(k) = key.filter(|&k| k <= group.len()) {
                    width_var = out_col(child, k - 1, lvl).and_then(|c| plain(&c.expr));
                }
                // (the GROUP BY as written: one item)
                let one = group_keys.unwrap_or(group.len()) == 1;
                break Err(distinct.unwrap_or(one && group.len() == 1 && key == Some(1)));
            }
            Plan::Agg { sets: Some(_), .. } => break Err(false),
            Plan::SetOp { .. } | Plan::RecursiveUnion { .. } | Plan::Append { apprelid: 0, .. } => {
                return SubCol {
                    var: Err(false),
                    width_var: None,
                };
            }
            _ => match distinct {
                Some(u) => break Err(u),
                None => break plain(&col.expr).ok_or(false),
            },
        };
    };
    SubCol { var, width_var }
}

/// The cost estimates of plan nodes, as costsize.c computes them for the
/// paths the nodes come from. EXPLAIN shows them; the planner's join
/// search compares them (`plan::joinpath`).
pub struct Estimator<'a> {
    pub(crate) cat: &'a CatalogSnapshot,
    pub(crate) cluster: &'a storage::Cluster,
    pub(crate) cp: Params,
    /// Tablespaces with their own `seq_page_cost` / `random_page_cost`.
    pub(crate) spc_costs: Vec<catalog::SpcCosts>,
    /// The materialized WITH queries by id (planned so far): plan, level.
    pub(crate) ctes: Vec<Option<(&'a Plan, usize)>>,
    /// Per query level: the WITH queries it materializes.
    pub(crate) level_ctes: Vec<&'a [usize]>,
    memo: RefCell<HashMap<*const Plan, Est>>,
    /// Partial joins' relation rows (their estimate is per worker).
    rel_rows: RefCell<HashMap<*const Plan, f64>>,
    /// (level, rti) → (tuples, rows, relid) of costed table scans
    /// (relid 0: function, subquery and CTE scans).
    rels: RefCell<HashMap<(usize, usize), RelStat>>,
    /// The entries of `rels` that are appendrel parents (their
    /// inheritance tree's statistics).
    inh_rels: RefCell<HashSet<(usize, usize)>>,
    /// The entries of `rels` that are VALUES lists (their columns count
    /// as unique: selfuncs.c get_variable_numdistinct, RTE_VALUES).
    values_rels: RefCell<HashSet<(usize, usize)>>,
    /// (level, rti) of costed subquery and CTE scans → the subquery's
    /// level and columns.
    subqs: RefCell<HashMap<(usize, usize), SubqueryCols>>,
    /// The root plan of each query level (where InitPlans are charged).
    pub(crate) roots: HashSet<*const Plan>,
    /// Per Append with initial pruning: the children that survive it.
    pruned: HashMap<*const Plan, Vec<bool>>,
    /// (level, rti) of the relations initial pruning removed
    /// (`es_unpruned_relids`' complement).
    pruned_rtis: HashSet<(usize, usize)>,
    /// Per finished query level, and for the one being planned
    /// (`LVL`): the attnums used above each scan (`reltarget`).
    pub(crate) reltargets: Vec<&'a HashMap<usize, crate::plan::AttSet>>,
    /// Per finished query level: [`crate::plan::Level::group_keys`].
    pub(crate) group_keys: Vec<usize>,
    pub(crate) reltarget_cur: Option<&'a HashMap<usize, crate::plan::AttSet>>,
    /// Per finished query level, and the current one: its inheritance
    /// members ([`crate::plan::Level::members`]).
    pub(crate) members: Vec<&'a crate::plan::InhMembers>,
    pub(crate) members_cur: Option<&'a crate::plan::InhMembers>,
    /// Per finished query level, and the current one:
    /// [`crate::plan::Level::or_sels`].
    pub(crate) or_sels: Vec<&'a crate::plan::OrSels>,
    pub(crate) or_sels_cur: Option<&'a crate::plan::OrSels>,
    /// The planner's `Env::expr_stats_denied`.
    pub(crate) expr_stats_denied: &'a [storage::Oid],
    /// The nested loop parameters of lateral PlaceHolderVars computed in
    /// a scan's quals, by the scanned relation: in the selectivity of
    /// those quals the PlaceHolderVar is a variable of that relation
    /// without statistics (examine_variable).
    pub(crate) phv_params: HashMap<usize, usize>,
    /// Join PlaceHolderVars over a plain column: that column (statistics
    /// look through them, selfuncs.c examine_variable).
    pub(crate) phv_vars: HashMap<(usize, i16), Var>,
    /// Nested loop parameters of lateral PlaceHolderVars over a constant:
    /// that constant (estimate_expression_value strips PlaceHolderVars).
    pub(crate) phv_consts: HashMap<usize, Expr>,
    /// The session, for foreign tables' remote estimates.
    pub(crate) fdw: Option<std::rc::Rc<crate::fdw::PlanCx<'a>>>,
}

impl<'a> Estimator<'a> {
    /// `get_tablespace_page_costs` of a relation: (seq, random).
    pub(crate) fn page_costs(&self, relid: storage::Oid) -> (f64, f64) {
        let (mut seq, mut rnd) = (self.cp.seq_page_cost, self.cp.random_page_cost);
        if !self.spc_costs.is_empty() {
            let spc = match self.cat.rel(relid).map_or(0, |c| c.reltablespace) {
                0 => self.cat.db.tablespace,
                s => s,
            };
            if let Some(&(_, s, r)) = self.spc_costs.iter().find(|c| c.0 == spc) {
                seq = s.unwrap_or(seq);
                rnd = r.unwrap_or(rnd);
            }
        }
        (seq, rnd)
    }

    pub(crate) fn new(cat: &'a CatalogSnapshot, cluster: &'a storage::Cluster, cp: Params) -> Self {
        Estimator {
            cat,
            cluster,
            cp,
            spc_costs: Vec::new(),
            ctes: Vec::new(),
            level_ctes: Vec::new(),
            memo: RefCell::default(),
            rel_rows: RefCell::default(),
            rels: RefCell::default(),
            inh_rels: RefCell::default(),
            values_rels: RefCell::default(),
            subqs: RefCell::default(),
            roots: HashSet::default(),
            pruned: HashMap::default(),
            pruned_rtis: HashSet::default(),
            reltargets: Vec::new(),
            group_keys: Vec::new(),
            reltarget_cur: None,
            members: Vec::new(),
            members_cur: None,
            or_sels: Vec::new(),
            or_sels_cur: None,
            expr_stats_denied: &[],
            phv_params: HashMap::default(),
            phv_vars: HashMap::default(),
            phv_consts: HashMap::default(),
            fdw: None,
        }
    }
}

/// An Agg's input column `i` over `child`: a Finalize Aggregate's group
/// columns are the Partial Aggregate's input's.
fn group_col(mut child: &Plan, mut i: usize, lvl: usize) -> Option<deparse::Col<'_>> {
    loop {
        match child {
            Plan::Gather { child: c, .. } | Plan::Sort { child: c, .. } => child = c,
            Plan::Agg {
                group,
                child: c,
                split: AggSplit::Initial,
                ..
            } => {
                i = group.get(i)?.col;
                child = c;
            }
            _ => return out_col(child, i, lvl),
        }
    }
}

/// A partial plan's workers (its path's `parallel_workers`): a parallel
/// scan's, a join's outer side's; 0: not partial.
pub(crate) fn partial_workers(p: &Plan) -> u32 {
    match p {
        Plan::NestLoop { outer, .. }
        | Plan::HashJoin { outer, .. }
        | Plan::MergeJoin { outer, .. } => partial_workers(outer),
        Plan::Hash { child, .. }
        | Plan::Sort { child, .. }
        | Plan::Material { child, .. }
        | Plan::Memoize { child, .. }
        | Plan::Agg { child, .. }
        | Plan::Project { child, .. }
        | Plan::Result {
            child: Some(child), ..
        }
        | Plan::SubqueryScan { child, .. } => partial_workers(child),
        // a scan computing PlaceHolderVars (the planner's virtual_scan)
        Plan::Append { children, .. } if children.len() == 1 => partial_workers(&children[0]),
        p => p.parallel_workers(),
    }
}

/// An inner join (unique-ified sides included).
pub(crate) fn is_inner(jt: JoinType) -> bool {
    matches!(
        jt,
        JoinType::Inner
            | JoinType::UniqueOuter
            | JoinType::UniqueInner
            | JoinType::UniqueInnerPartial
    )
}

/// A foreign join's scan columns and whether its local join plan
/// returns exactly them ([`Ex::epq_tlists`]).
type EpqTlist<'a> = (&'a [(usize, i16)], bool);

/// `ExplainState` plus the deparse context.
pub(crate) struct Ex<'a> {
    e: Estimator<'a>,
    sp: &'a SearchPath,
    io: IoCx<'a>,
    p: &'a Planned,
    opts: Opts,
    /// The enable_* settings planning used.
    enable: crate::plan::indxpath::Enable,
    out: Out,
    /// Unique alias of each scanned range table entry, by (level, rti)
    /// (`select_rtable_names_for_explain`).
    names: HashMap<(usize, usize), String>,
    /// The entries a relation scan node reads, by (level, rti).
    scanned: HashSet<(usize, usize)>,
    /// What OLD and NEW print as (the ModifyTable's own names).
    ret_alias: [String; 2],
    rtable_size: usize,
    /// What a PARAM_EXEC Param prints as (`find_param_referent`).
    params: RefCell<HashMap<usize, String>>,
    /// The expression a SubPlan argument Param stands for (its field names).
    param_refs: RefCell<HashMap<usize, (Expr, &'a Plan, usize)>>,
    printed: HashSet<usize>,
    /// SubPlans in a hash join's inner hash keys, for its Hash node to
    /// show (stock's Hash evaluates them, and shows them first).
    hash_sps: HashMap<*const Plan, Vec<&'a SubPlan>>,
    /// The inputs of Sorts computing key expressions, with them: the
    /// input computes them (createplan.c prepare_sort_from_pathkeys adds
    /// them to its target list).
    sort_inputs: HashMap<*const Plan, &'a [Expr]>,
    /// Levels with MIN/MAX InitPlans: their childless `Result` is the
    /// one made for them (`RESULT_TYPE_MINMAX`).
    minmax_levels: HashSet<usize>,
    /// The input of the WindowAgg being shown (else null): a window
    /// function it computes prints bare, one from below parenthesized
    /// (get_variable).
    cur_window: std::cell::Cell<*const Plan>,
    /// Deparsing a window function's arguments: an aggregate they read is
    /// the child's output column, parenthesized (get_variable).
    win_args: std::cell::Cell<bool>,
    /// The indexed expressions of the index-only scan's quals being shown:
    /// stock's INDEX_VAR Vars over a non-Var index column print
    /// parenthesized (ruleutils.c get_special_variable), over a relabeled
    /// column as the bare column.
    index_exprs: RefCell<Vec<*const Expr>>,
    /// Subquery scans setrefs.c removes though their subquery has resjunk
    /// columns (`shown_junk`), found by [`Self::junk_trivial`].
    trivial: HashSet<*const Plan>,
    /// The nodes of a foreign join's local join plan (EvalPlanQual) and
    /// the join's scan columns (`fdw_scan_tlist`): `true`, its join returns
    /// exactly them (postgres_fdw's change_plan_targetlist); `false`, it
    /// and the Sort over it return their own target and the scan columns
    /// missing from it (add_paths_with_pathkeys_for_rel).
    epq_tlists: HashMap<*const Plan, EpqTlist<'a>>,
    /// The nodes the planner hooks disabled
    /// ([`ext::hooks::Planning::disabled_nodes`]).
    hooks_disabled: HashSet<*const Plan>,
    /// The outer sides of the nested loops whose inner side is being
    /// shown, innermost last (`find_param_referent`'s ancestors).
    nl_outer: RefCell<Vec<(&'a Plan, usize)>>,
    windows: HashMap<u32, String>,
    ctx: &'a QueryCtx<'a>,
    /// EXPLAIN ANALYZE's numbers.
    stats: Option<std::rc::Rc<Instrumentation>>,
    /// The loaded libraries' EXPLAIN hooks, and the first error of a
    /// per-node one.
    hooks: Vec<&'static dyn ext::hooks::ExplainHook>,
    hook_error: Option<errors::PgError>,
    /// The next `plan_node_id`; the statement's result relation; and
    /// whether its range table is empty (an RTE_RESULT).
    plan_node_id: std::cell::Cell<usize>,
    result_relation: usize,
    no_rtable: bool,
    /// Rescans of the node being shown (a nested loop's inner side).
    mult: f64,
    /// Values of the external Params (EXPLAIN EXECUTE of a generic plan).
    ext_params: Vec<Option<types::Datum>>,
}

impl<'a> std::ops::Deref for Ex<'a> {
    type Target = Estimator<'a>;
    fn deref(&self) -> &Estimator<'a> {
        &self.e
    }
}

impl std::ops::DerefMut for Ex<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.e
    }
}

impl<'a> Ex<'a> {
    #[allow(dead_code)]
    fn new(ctx: &'a QueryCtx, p: &'a Planned, opts: &Opts, cp: Params) -> Ex<'a> {
        Self::with_params(ctx, p, opts, cp, Vec::new())
    }

    /// [`new`](Self::new) for a plan whose external Params have values.
    fn with_params(
        ctx: &'a QueryCtx,
        p: &'a Planned,
        opts: &Opts,
        cp: Params,
        ext_params: Vec<Option<types::Datum>>,
    ) -> Ex<'a> {
        let mut e = Estimator::new(ctx.catalog, ctx.xact.cluster(), cp);
        e.ctes = p
            .ctes
            .iter()
            .zip(&p.cte_info)
            .map(|(c, i)| Some((c, i.1)))
            .collect();
        e.level_ctes = p.levels.iter().map(|l| &l.ctes[..]).collect();
        e.reltargets = p.levels.iter().map(|l| &l.reltarget).collect();
        e.group_keys = p.levels.iter().map(|l| l.group_keys).collect();
        e.members = p.levels.iter().map(|l| &l.members).collect();
        e.or_sels = p.levels.iter().map(|l| &l.or_sels).collect();
        e.expr_stats_denied = &p.expr_stats_denied;
        e.spc_costs = ctx
            .catalog
            .tablespace_page_costs(ctx.xact)
            .unwrap_or_default();
        e.fdw = (crate::copy::bare_cx(ctx).io.env)
            .map(|env| std::rc::Rc::new(crate::fdw::PlanCx::new(ctx.catalog, env)));
        let mut ex = Ex {
            e,
            sp: ctx.search_path,
            io: IoCx {
                cat: ctx.catalog,
                sp: ctx.search_path,
                cfg: ctx.output,
                dt: ctx.dt,
                env: None,
            },
            p,
            opts: opts.clone(),
            enable: Default::default(),
            out: Out::new(opts.format),
            names: HashMap::default(),
            scanned: HashSet::default(),
            ret_alias: match &p.plan {
                Plan::ModifyTable {
                    returning_aliases, ..
                } => [
                    returning_aliases[0].clone().unwrap_or_else(|| "old".into()),
                    returning_aliases[1].clone().unwrap_or_else(|| "new".into()),
                ],
                _ => ["old".into(), "new".into()],
            },
            // ExplainPrintPlan: the first GROUP entry doesn't count.
            rtable_size: p
                .levels
                .iter()
                .map(|l| match l.dead {
                    true => l.rtes().iter().filter(|r| r.relid != 0).count(),
                    false => l.rtes().len() - l.pruned,
                })
                .sum::<usize>()
                - p.levels.iter().flat_map(|l| l.rtes()).any(|r| r.group) as usize,
            params: RefCell::default(),
            param_refs: RefCell::default(),
            printed: HashSet::default(),
            hash_sps: HashMap::default(),
            sort_inputs: HashMap::default(),
            minmax_levels: HashSet::default(),
            cur_window: std::cell::Cell::new(std::ptr::null()),
            win_args: std::cell::Cell::new(false),
            index_exprs: RefCell::default(),
            trivial: HashSet::default(),
            epq_tlists: HashMap::default(),
            hooks_disabled: HashSet::default(),
            nl_outer: RefCell::default(),
            windows: HashMap::default(),
            ctx,
            stats: None,
            hooks: crate::modules::explain_hooks(&ctx.catalog.rows.libraries, &ctx.guc.guc()),
            hook_error: None,
            plan_node_id: Default::default(),
            result_relation: 0,
            no_rtable: false,
            mult: 1.0,
            ext_params,
        };
        ex.roots.insert(&p.plan as *const Plan);
        if let Plan::Gather {
            child,
            single_copy: true,
            ..
        } = &p.plan
        {
            ex.roots.insert(&**child as *const Plan);
        }
        ex.roots.extend(p.ctes.iter().map(|c| c as *const Plan));
        // ExplainPreScanNode: the entries scans read (not those of
        // subquery scans setrefs.c removes).
        let mut used = HashSet::default();
        let top = p.levels.len().saturating_sub(1);
        let mut trivial = HashSet::default();
        ex.junk_trivial(shown_root(&p.plan), top, true, CP_EXACT_TLIST, &mut trivial);
        ex.trivial = trivial;
        ex.prescan(&p.plan, top, &mut used);
        for sp in p.levels.iter().flat_map(|l| &l.dead_init) {
            ex.prescan(&sp.plan, sp.level, &mut used);
        }
        for (i, c) in p.ctes.iter().enumerate() {
            ex.prescan(c, p.cte_info.get(i).map_or(top, |c| c.1), &mut used);
        }
        // set_rtable_names over the flattened range table: the
        // statement's level first, then the subqueries its plan scans in
        // the order set_plan_references reaches them, then the others as
        // planned.
        fn scanned(p: &Plan, out: &mut Vec<usize>) {
            if let Plan::SubqueryScan { level: Some(l), .. } = p
                && !out.contains(l)
            {
                out.push(*l);
            }
            plan_children(p).into_iter().for_each(|c| scanned(c, out));
        }
        let mut order = vec![top];
        scanned(&p.plan, &mut order);
        order.extend((0..top).filter(|l| !order.contains(l)).collect::<Vec<_>>());
        let mut taken: HashSet<String> = HashSet::default();
        for lvl in order {
            let rtes = p.levels[lvl].rtes();
            // a childless parent scanned itself is named where stock's
            // scan of its member entry is (see RteName::member)
            let moved = |i: usize| {
                let m = rtes[i].member;
                m > 0 && !used.contains(&(lvl, m)) && ex.scanned.contains(&(lvl, i + 1))
            };
            let mut seq = Vec::new();
            for i in 0..rtes.len() {
                if !moved(i) {
                    seq.push(i);
                }
                seq.extend((0..i).filter(|&k| moved(k) && rtes[k].member == i + 1));
            }
            for i in seq {
                let r = &rtes[i];
                let (Some(name), true) = (&r.refname, used.contains(&(lvl, i + 1))) else {
                    continue;
                };
                let mut n = name.clone();
                let mut k = 0;
                while taken.contains(&n) {
                    k += 1;
                    n = crate::ruleutils::suffixed(name, k);
                }
                taken.insert(n.clone());
                ex.names.insert((lvl, i + 1), n);
            }
        }
        ex.nestloop_params(&p.plan, top);
        for (i, c) in p.ctes.iter().enumerate() {
            ex.nestloop_params(c, p.cte_info.get(i).map_or(top, |c| c.1));
        }
        ex
    }

    /// What each nested loop parameter prints as (they can show up in
    /// nodes above the loop, through a LATERAL subquery's outputs).
    fn nestloop_params(&self, p: &'a Plan, lvl: usize) {
        let sh = shown(p, lvl);
        let mut sps = Vec::new();
        for e in self.node_exprs(&sh) {
            subplans(e.0, &mut sps);
        }
        sps.extend(prune_subplans(sh.p));
        for sp in sps {
            self.nestloop_params(&sp.plan, sp.level);
        }
        // (before the children too: a lower loop's referent can read this
        // loop's parameter, as a PlaceHolderVar computed over its inner
        // side's parameterized path)
        let own = |ex: &Self| {
            if let Plan::NestLoop { params, outer, .. } = sh.p {
                for (id, e) in params {
                    let s = ex.referent(e, outer, sh.lvl);
                    ex.params.borrow_mut().insert(*id, s);
                }
            }
        };
        own(self);
        for (c, l, _) in self.children(&sh) {
            self.nestloop_params(c, l);
        }
        // (after the children: a referent can read a lower loop's parameter)
        own(self);
    }

    fn prescan(&mut self, p: &Plan, lvl: usize, used: &mut HashSet<(usize, usize)>) {
        let sh = shown_junk(p, lvl, self.trivial.contains(&(p as *const Plan)), false);
        if let Some(t) = sh.top {
            self.roots.insert(t as *const Plan);
        }
        let (p, lvl) = (sh.p, sh.lvl);
        match p {
            Plan::SeqScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. }
            | Plan::ValuesScan { scanrelid, .. }
            | Plan::FunctionScan { scanrelid, .. }
            | Plan::TableFuncScan { scanrelid, .. }
            | Plan::CteScan { scanrelid, .. }
            | Plan::WorkTableScan { scanrelid, .. } => {
                used.insert((lvl, *scanrelid));
                self.scanned.insert((lvl, *scanrelid));
            }
            Plan::SubqueryScan { scanrelid, .. } if *scanrelid != SETOP_VARNO => {
                used.insert((lvl, *scanrelid));
            }
            Plan::ModifyTable {
                rti,
                returning,
                children,
                ..
            } => {
                used.insert((lvl, *rti));
                // ExplainPreScanNode: RETURNING's Vars are the first result
                // relation's
                if let (false, Some(c)) = (returning.is_empty(), children.first()) {
                    used.insert((lvl, c.rti));
                }
            }
            // A one-partition Append is removed (setrefs.c), the parent
            // with it.
            Plan::Append {
                apprelid,
                children,
                prune,
                ..
            } if *apprelid > 0 && (children.len() > 1 || !prune.is_empty()) => {
                used.insert((lvl, *apprelid));
                // ExecDoInitialPruning, as ExecutorStart does it (not for
                // GENERIC_PLAN: EXEC_FLAG_EXPLAIN_GENERIC, parameters unknown)
                if prune.iter().any(|pr| pr.initial) && !self.opts.generic {
                    let mut cx = crate::copy::bare_cx(self.ctx);
                    cx.ext_params = self.ext_params.clone();
                    let mask = crate::plan::partprune::append_mask(&cx, prune, true)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| vec![true; children.len()]);
                    fn scans(p: &Plan, lvl: usize, out: &mut HashSet<(usize, usize)>) {
                        out.extend(deparse::scanrelid(p).map(|r| (lvl, r)));
                        same_level_children(p).for_each(|c| scans(c, lvl, out));
                    }
                    for (c, _) in children.iter().zip(&mask).filter(|(_, k)| !**k) {
                        scans(c, lvl, &mut self.pruned_rtis);
                    }
                    self.pruned.insert(p as *const Plan, mask);
                }
            }
            Plan::Dummy { relids, .. } => used.extend(relids.iter().map(|&r| (lvl, r))),
            Plan::ForeignRel { relids, .. } => {
                used.extend(relids.iter().map(|&r| (lvl, r)));
                self.scanned.extend(relids.iter().map(|&r| (lvl, r)));
            }
            // a partitionwise join's Append: its parents
            Plan::Append { cols, .. } if pw_join_append(p) => {
                used.extend(cols.iter().map(|&r| (lvl, r as usize)));
            }
            // a sub-partitioned partition's grouping Append (partagg.rs):
            // its relation
            Plan::Append {
                apprelid: 0,
                relid,
                cols,
                ..
            } if *relid != 0 => {
                used.extend(cols.iter().map(|&r| (lvl, r as usize)));
            }
            Plan::WindowAgg { clause, .. } => {
                if let Some(n) = &clause.name {
                    self.windows.insert(clause.winref, n.clone());
                }
            }
            _ => {}
        }
        let mut sps = Vec::new();
        for e in self.node_exprs(&sh) {
            subplans(e.0, &mut sps);
        }
        sps.extend(prune_subplans(p));
        for sp in sps {
            let kind = if is_init_plan(sp) {
                "InitPlan"
            } else if sp.use_hash_table {
                "hashed SubPlan"
            } else {
                "SubPlan"
            };
            for (i, id) in sp.param_ids.iter().enumerate() {
                let s = format!("({kind} {}).col{}", sp.plan_name, i + 1);
                self.params.borrow_mut().insert(*id, s);
            }
            self.roots.insert(&*sp.plan as *const Plan);
            self.prescan(&sp.plan, sp.level, used);
        }
        for c in self.children(&sh) {
            if let Plan::SubqueryScan { level: Some(_), .. } = sh.p {
                self.roots.insert(c.0 as *const Plan);
            }
            self.prescan(c.0, c.1, used);
        }
    }

    pub(super) fn window_name(&self, winref: u32) -> String {
        self.windows
            .get(&winref)
            .cloned()
            .unwrap_or_else(|| format!("w{winref}"))
    }

    /// The `securityQuals` of the relation table scan `p` reads.
    fn scan_security(&self, p: &Plan, lvl: usize) -> &'a [Expr] {
        match p {
            Plan::SeqScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. } => (self.p.levels.get(lvl))
                .and_then(|l| l.rtes().get(scanrelid - 1))
                .map_or(&[], |r| &r.security_quals[..]),
            _ => &[],
        }
    }

    /// `show_qual`: `quals` as one AND, labeled.
    fn show_qual(&mut self, label: &str, quals: &[At<'a>], prefix: bool) {
        self.show_qual_sorted(label, quals, prefix, true);
    }

    /// `show_qual`; `sort`: the quals are a Filter, whose order
    /// `order_qual_clauses` set at plan time.
    fn show_qual_sorted(&mut self, label: &str, quals: &[At<'a>], prefix: bool, sort: bool) {
        if quals.is_empty() {
            return;
        }
        // order_qual_clauses: by security level, then cheapest first
        // (stable).
        let mut quals = quals.to_vec();
        // (quals merged in from above the scan are user quals)
        let sec = (quals.iter())
            .map(|q| self.scan_security(q.1, q.2))
            .find(|s| !s.is_empty())
            .unwrap_or(&[]);
        let user = (quals.first())
            .and_then(|q| self.p.levels.get(q.2))
            .map_or(0, |l| {
                (l.rtes().iter())
                    .map(|r| r.security_quals.len())
                    .max()
                    .unwrap_or(0)
            });
        quals.sort_by(|a, b| {
            if !sort {
                return std::cmp::Ordering::Equal;
            }
            let key = |q: &At<'a>| {
                let c = self.qual_cost([q.0]).per_tuple;
                let l = crate::plan::qual_security_level(self.cat, &self.cp, sec, user, q.0, c);
                (l, c)
            };
            let (ka, kb) = (key(a), key(b));
            ka.0.cmp(&kb.0)
                .then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
        });
        let parts: Vec<String> = quals
            .iter()
            .map(|(e, ctx, l)| self.deparse(e, ctx, *l, prefix, false))
            .collect();
        let s = if parts.len() == 1 {
            parts.into_iter().next().unwrap_or_default()
        } else {
            format!("({})", parts.join(" AND "))
        };
        self.out.text(label, &s);
    }

    /// A merge join's "Merge Cond": a side computed by the Sort below
    /// (a resjunk sort column) shows as a reference to it, parenthesized.
    fn show_merge_cond(
        &mut self,
        conds: &'a [Expr],
        p: &'a Plan,
        sides: [&'a Plan; 2],
        lvl: usize,
        prefix: bool,
    ) {
        if conds.is_empty() {
            return;
        }
        let computed = |side: &Plan, arg: &Expr| {
            let side = match side {
                Plan::Material { child, .. } => child,
                s => s,
            };
            matches!(side, Plan::Sort { exprs, .. } if exprs.contains(cost::strip(arg)))
        };
        let parts: Vec<String> = conds
            .iter()
            .map(|c| {
                let full = self.deparse(c, p, lvl, prefix, false);
                let Expr::Op(o) = c else { return full };
                let (Some(a), Some(b)) = (o.args.first(), o.args.get(1)) else {
                    return full;
                };
                let (da, db) = (
                    self.deparse(a, p, lvl, prefix, false),
                    self.deparse(b, p, lvl, prefix, false),
                );
                let Some(mid) = (full.strip_prefix('('))
                    .and_then(|r| r.strip_prefix(da.as_str()))
                    .and_then(|r| r.strip_suffix(')'))
                    .and_then(|r| r.strip_suffix(db.as_str()))
                else {
                    return full;
                };
                let wrap = |s: String, yes: bool| if yes { format!("({s})") } else { s };
                // (a key the scan computing PlaceHolderVars computes: its
                // expression as that scan shows it)
                let virt = |side: &'a Plan, arg: &Expr| {
                    let side = match side {
                        Plan::Material { child, .. } => child,
                        s => s,
                    };
                    let Plan::Sort { exprs, child, .. } = side else {
                        return None;
                    };
                    if virtual_member(child).is_none() && !matches!(**child, Plan::Project { .. }) {
                        return None;
                    }
                    let k = exprs.iter().position(|e| e == cost::strip(arg))?;
                    let c = deparse::out_col(side, child.layout().len() + k, lvl)?;
                    Some(self.deparse_ref(&c, prefix, false))
                };
                let (va, vb) = (virt(sides[0], a), virt(sides[1], b));
                format!(
                    "({}{mid}{})",
                    va.unwrap_or_else(|| wrap(da, computed(sides[0], a))),
                    vb.unwrap_or_else(|| wrap(db, computed(sides[1], b)))
                )
            })
            .collect();
        let s = if parts.len() == 1 {
            parts.into_iter().next().unwrap_or_default()
        } else {
            format!("({})", parts.join(" AND "))
        };
        self.out.text("Merge Cond", &s);
    }

    /// `show_grouping_sets`: each rollup's sets (and its Sort Key when it
    /// sorts again).
    fn grouping_sets(&mut self, s: &'a AggSets, child: &'a Plan, lvl: usize) {
        let text = self.out.format == Format::Text;
        self.out
            .open_group("Grouping Sets", Some("Grouping Sets"), false);
        let top_hashed = matches!(s.strategy(), "Hashed" | "Mixed");
        for (i, r) in s.rollups.iter().enumerate() {
            let (key, keys) = if r.hashed.is_some() || (i == 0 && top_hashed) {
                ("Hash Key", "Hash Keys")
            } else {
                ("Group Key", "Group Keys")
            };
            self.out.open_group("Grouping Set", None, true);
            if r.sort {
                let k = self.keys(child, lvl, r.keys.iter().map(|k| (k.col, Some(k))));
                self.out.list("Sort Key", &k);
                if text {
                    self.out.indent += 1;
                }
            }
            self.out.open_group(keys, Some(keys), false);
            for &n in &r.lens {
                let k = self.keys(child, lvl, r.keys[..n].iter().map(|k| (k.col, None)));
                if k.is_empty() && text {
                    self.out.text(key, "()");
                } else {
                    self.out.list_nested(key, &k);
                }
            }
            self.out.close_group(keys, false);
            if r.sort && text {
                self.out.indent -= 1;
            }
            self.out.close_group("Grouping Set", true);
        }
        self.out.close_group("Grouping Sets", false);
    }

    /// Sort or group keys of `child`'s output columns.
    /// `show_incremental_sort_group_info`.
    fn incsort_group(&mut self, g: &crate::exec::instr::GroupInfo, label: &str) {
        let methods: Vec<String> = [
            (1, "top-N heapsort"),
            (2, "quicksort"),
            (4, "external sort"),
            (8, "external merge"),
        ]
        .into_iter()
        .filter(|(b, _)| g.methods & b != 0)
        .map(|(_, m)| m.to_string())
        .collect();
        let avg = (g.total_kb / g.count) as i64;
        let avg_disk = (g.total_disk_kb / g.count) as i64;
        if self.out.format == Format::Text {
            self.out.indent_text();
            let s = if methods.len() > 1 { "s" } else { "" };
            self.out.buf.push_str(&format!(
                "{label} Groups: {}  Sort Method{s}: {}",
                g.count,
                methods.join(", ")
            ));
            if g.max_kb > 0 {
                self.out.buf.push_str(&format!(
                    "  Average Memory: {avg}kB  Peak Memory: {}kB",
                    g.max_kb
                ));
            }
            if g.max_disk_kb > 0 {
                self.out.buf.push_str(&format!(
                    "  Average Disk: {avg_disk}kB  Peak Disk: {}kB",
                    g.max_disk_kb
                ));
            }
            self.out.buf.push('\n');
        } else {
            let name = format!("{label} Groups");
            self.out
                .open_group("Incremental Sort Groups", Some(&name), true);
            self.out.integer("Group Count", None, g.count as i64);
            self.out.list("Sort Methods Used", &methods);
            if g.max_kb > 0 {
                self.out
                    .open_group("Sort Space", Some("Sort Space Memory"), true);
                self.out.integer("Average Sort Space Used", Some("kB"), avg);
                self.out
                    .integer("Peak Sort Space Used", Some("kB"), g.max_kb as i64);
                self.out.close_group("Sort Space", true);
            }
            if g.max_disk_kb > 0 {
                self.out
                    .open_group("Sort Space", Some("Sort Space Disk"), true);
                self.out
                    .integer("Average Sort Space Used", Some("kB"), avg_disk);
                self.out
                    .integer("Peak Sort Space Used", Some("kB"), g.max_disk_kb as i64);
                self.out.close_group("Sort Space", true);
            }
            self.out.close_group("Incremental Sort Groups", true);
        }
    }

    fn keys(
        &self,
        child: &'a Plan,
        lvl: usize,
        keys: impl Iterator<Item = (usize, Option<&'a SortKey>)>,
    ) -> Vec<String> {
        self.keys_as(child, lvl, keys, true)
    }

    /// `keys`; `group` false (WindowAgg's keys) always names the child's
    /// output column, as sort keys do.
    fn keys_as(
        &self,
        child: &'a Plan,
        lvl: usize,
        keys: impl Iterator<Item = (usize, Option<&'a SortKey>)>,
        group: bool,
    ) -> Vec<String> {
        let prefix = self.rtable_size > 1 || self.opts.verbose;
        let sh = shown(child, lvl);
        // a trivial Subquery Scan folded away: the keys are its subquery's
        // target list entries (show_sort_group_keys over the child setrefs
        // put in its place), an InitPlan's output bare
        // ponytail: only Params and SubPlans (others parenthesize alike)
        let through = group && !sh.folded.is_empty() && sh.proj.is_none();
        keys.map(|(col, sk)| {
            let c = match through {
                true => out_col(sh.p, col, sh.lvl)
                    .filter(|c| matches!(*c.expr, Expr::Param(_) | Expr::SubPlan(_))),
                false => None,
            };
            // (over an aggregating subquery: the scan's column is the
            // subquery's tlist entry, its aggregate named bare)
            let c = c.or_else(|| match (group, sh.p) {
                (true, Plan::Agg { .. }) => folded_col(&sh, out_col(child, col, lvl)?),
                _ => None,
            });
            let c = c
                .or_else(|| out_col(child, col, lvl))
                .or_else(|| out_col(sh.p, col, sh.lvl));
            let mut s = match c {
                // a group key over a ProjectSet: its tlist entry, a bare SRF
                // call unparenthesized
                Some(c)
                    if group
                        && sk.is_none()
                        && matches!(sh.p, Plan::ProjectSet { .. })
                        && !matches!(child, Plan::Sort { .. }) =>
                {
                    self.deparse_top(&c.expr, c.ctx, c.lvl, prefix)
                }
                // a Group Key over an aggregating child names its aggregate
                // as that child's tlist has it (show_sort_group_keys; a
                // Sort or Gather passes its input's columns on)
                Some(c)
                    if group
                        && !matches!(child, Plan::Sort { .. } | Plan::Gather { .. })
                        && sk.is_none()
                        && (matches!(sh.p, Plan::Agg { .. })
                            || !matches!(*c.expr, Expr::Var(_))) =>
                {
                    self.deparse(&c.expr, c.ctx, c.lvl, prefix, true)
                }
                // a constant of the child's own tlist stays one (setrefs.c
                // set_dummy_tlist_references, search_indexed_tlist_for_non_var);
                // a RESULT relation's is a pulled-up output (a PlaceHolderVar)
                Some(c)
                    if let Some(k) = self.setop_const(&c)
                        && !matches!(k.ctx, Plan::Result { child: None, .. })
                        && !through_append(child, k.ctx) =>
                {
                    self.deparse(&k.expr, k.ctx, k.lvl, prefix, true)
                }
                // a constant sort column of the child's tlist is shown as
                // it is (ruleutils.c: a Const needs no parentheses; under
                // grouping sets it is a nullable grouped column); a window
                // key too (show_window_keys), not over a WindowAgg (its
                // tlist references its input's)
                Some(c)
                    if (sk.is_some() || !group && !matches!(child, Plan::WindowAgg { .. }))
                        && let Some(c) = self.winkey_const(&c)
                        && !self.p.levels.get(c.lvl).is_some_and(|l| l.grouping_sets) =>
                {
                    self.deparse(&c.expr, c.ctx, c.lvl, prefix, true)
                }
                // a collation-only RelabelType (COLLATE in ORDER BY) shows its argument
                Some(mut c) if sk.is_some() => {
                    if let Expr::Relabel(r) = &*c.expr
                        && r.arg.typ() == r.resulttype
                        && r.arg.typmod() == r.resulttypmod
                    {
                        c.expr = std::borrow::Cow::Owned((*r.arg).clone());
                    }
                    self.deparse_ref(&c, prefix, true)
                }
                // a group key computed by the shown child itself (an unpulled
                // grouping-sets subquery folded onto its scan: stock pulls it
                // up, so the scan's tlist computes it) is its tlist entry
                Some(c)
                    if group
                        && sk.is_none()
                        && let Some(k) = self.computed_at(&c, sh.p) =>
                {
                    self.deparse(&k.expr, k.ctx, k.lvl, prefix, true)
                }
                Some(c) => self.deparse_ref(&c, prefix, true),
                None => "?".into(),
            };
            if let Some(k) = sk {
                // show_sortorder_options: COLLATE if not the type's default
                // (a scan column's type: its comparison function's input)
                if let Some(coll) = k.collation.filter(|&c| c != 0)
                    && let Some(c) = out_col(child, col, lvl).or_else(|| out_col(sh.p, col, sh.lvl))
                    && let Some(t) = match c.expr.typ() {
                        0 => self
                            .cat
                            .proc(k.cmp_proc)
                            .and_then(|p| p.proargtypes.first().copied()),
                        t => Some(t),
                    }
                    && self.cat.typ(t).is_some_and(|t| t.typcollation != coll)
                {
                    s.push_str(&format!(" COLLATE {}", self.collation_name(coll)));
                }
                // the type cache's `<` / `>` are its default btree opclass's
                // (over a binary-coercible input type, maybe): a sort by the
                // type's own operator in that family names it.
                // ponytail: as `<` / `>`, the family's own names unread
                let typ = out_col(child, col, lvl)
                    .or_else(|| out_col(sh.p, col, sh.lvl))
                    .map_or(0, |c| c.expr.typ());
                let strategy = if k.reverse { 5 } else { 1 };
                // (a merge join's Sort with no comparison function for the
                // type in the family: the type has its own operator there)
                let using = (typ == 0 && k.cmp_proc == 0)
                    || typ != 0
                        && match self.cat.default_opclass(typ, 403) {
                            Ok(None) => true,
                            Ok(Some(o)) => self.cat.opclass(o).is_some_and(|opc| {
                                opc.opcintype != typ
                                    && self.cat.amop(opc.opcfamily, typ, typ, strategy).is_some()
                            }),
                            Err(_) => false,
                        };
                // a sort operator of another family than the type's
                // default one: its own name (ponytail: never qualified)
                let fam_op = k.opfamily.and_then(|(fam, ity)| {
                    let t = if typ != 0 { typ } else { ity };
                    let def = (self.cat.default_opclass(t, 403).ok().flatten())
                        .and_then(|o| self.cat.opclass(o))
                        .map(|o| o.opcfamily);
                    if def.is_none_or(|d| d == fam) {
                        return None;
                    }
                    let a = self.cat.amop(fam, ity, ity, strategy)?;
                    self.cat.oper(a.amopopr).map(|o| o.oprname.clone())
                });
                if let Some(op) = fam_op {
                    s.push_str(&format!(" USING {op}"));
                } else if using {
                    s.push_str(if k.reverse { " USING >" } else { " USING <" });
                } else if k.reverse {
                    s.push_str(" DESC");
                }
                if k.nulls_first && !k.reverse {
                    s.push_str(" NULLS FIRST");
                } else if !k.nulls_first && k.reverse {
                    s.push_str(" NULLS LAST");
                }
            }
            s
        })
        .collect()
    }

    /// `show_window_keys`: the child's own tlist entries, as they are when
    /// the child computes them (the projection under a window whose input
    /// came sorted), else as references to its input's (a Sort's).
    fn window_keys(&self, child: &'a Plan, lvl: usize, keys: &[SortKey]) -> String {
        if let Plan::Result {
            tlist, child: c, ..
        } = child
        {
            let prefix = self.rtable_size > 1 || self.opts.verbose;
            let ctx = c.as_deref().unwrap_or(child);
            let keys = keys
                .iter()
                .map(|k| self.deparse(&tlist[k.col], ctx, lvl, prefix, true));
            return keys.collect::<Vec<_>>().join(", ");
        }
        self.keys_as(child, lvl, keys.iter().map(|k| (k.col, None)), false)
            .join(", ")
    }

    /// `ExplainTargetRel`.
    fn target_rel(&mut self, p: &Plan, lvl: usize) {
        // (ExplainNode shows no target for a NamedTuplestoreScan)
        if is_enr_scan(p) {
            return;
        }
        let (rti, objectname, tag): (usize, Option<String>, &str) = match p {
            Plan::SeqScan {
                scanrelid, relid, ..
            }
            | Plan::IndexScan {
                scanrelid, relid, ..
            }
            | Plan::BitmapHeapScan {
                scanrelid, relid, ..
            }
            | Plan::TidScan {
                scanrelid, relid, ..
            } => (
                *scanrelid,
                self.cat.rel(*relid).map(|r| r.relname.clone()),
                "Relation Name",
            ),
            Plan::ModifyTable { rti, relid, .. } => (
                *rti,
                self.cat.rel(*relid).map(|r| r.relname.clone()),
                "Relation Name",
            ),
            Plan::FunctionScan {
                scanrelid,
                functions,
                ..
            } => {
                let name = match functions.as_slice() {
                    [f] => match &f.funcexpr {
                        Expr::Func(fe) => self.cat.proc(fe.funcid).map(|p| p.proname.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                (*scanrelid, name, "Function Name")
            }
            Plan::TableFuncScan { scanrelid, tf, .. } => {
                let name = match tf.plan {
                    crate::nodes::TableFuncPlan::Xml(_) => "xmltable",
                    crate::nodes::TableFuncPlan::Json(_) => "json_table",
                };
                (*scanrelid, Some(name.into()), "Table Function Name")
            }
            Plan::ValuesScan { scanrelid, .. } | Plan::SubqueryScan { scanrelid, .. } => {
                (*scanrelid, None, "")
            }
            Plan::CteScan { scanrelid, .. } | Plan::WorkTableScan { scanrelid, .. } => {
                let rte = self.p.levels[lvl].rtes().get(scanrelid - 1);
                (*scanrelid, rte.and_then(|r| r.ctename.clone()), "CTE Name")
            }
            _ => return,
        };
        let namespace = match p {
            Plan::SeqScan { relid, .. }
            | Plan::IndexScan { relid, .. }
            | Plan::BitmapHeapScan { relid, .. }
            | Plan::TidScan { relid, .. }
            | Plan::ModifyTable { relid, .. }
                if self.opts.verbose =>
            {
                self.cat
                    .rel(*relid)
                    .and_then(|r| self.cat.namespace(r.relnamespace))
                    // get_namespace_name_or_temp
                    .map(|n| match n.nspname.starts_with("pg_temp_") {
                        true => "pg_temp".to_string(),
                        false => n.nspname.clone(),
                    })
            }
            Plan::FunctionScan { functions, .. } if self.opts.verbose && objectname.is_some() => {
                match &functions[0].funcexpr {
                    Expr::Func(fe) => self
                        .cat
                        .proc(fe.funcid)
                        .and_then(|p| self.cat.namespace(p.pronamespace))
                        .map(|n| n.nspname.clone()),
                    _ => None,
                }
            }
            _ => None,
        };
        let refname = self
            .names
            .get(&(lvl, rti))
            .cloned()
            .or_else(|| {
                self.p.levels[lvl]
                    .rtes()
                    .get(rti - 1)
                    .and_then(|r| r.refname.clone())
            })
            .unwrap_or_default();
        let q = |s: &str| guc::quote_identifier(s, false);
        if self.out.format == Format::Text {
            let b = &mut self.out.buf;
            b.push_str(" on");
            match (&namespace, &objectname) {
                (Some(n), Some(o)) => b.push_str(&format!(" {}.{}", q(n), q(o))),
                (None, Some(o)) => b.push_str(&format!(" {}", q(o))),
                _ => {}
            }
            if objectname.as_deref() != Some(refname.as_str()) {
                b.push_str(&format!(" {}", q(&refname)));
            }
        } else {
            if let (false, Some(o)) = (tag.is_empty(), &objectname) {
                self.out.text(tag, o);
            }
            if let Some(n) = &namespace {
                self.out.text("Schema", n);
            }
            self.out.text("Alias", &refname);
        }
    }

    /// `ExplainNode`.
    fn node(
        &mut self,
        raw: &'a Plan,
        lvl: usize,
        relationship: Option<&str>,
        plan_name: Option<String>,
        top: bool,
        flags: u8,
    ) {
        let physical = !top && flags & (CP_EXACT_TLIST | CP_SMALL_TLIST) == 0;
        let sh = shown_junk(
            raw,
            lvl,
            self.trivial.contains(&(raw as *const Plan)),
            physical,
        );
        let est = match sh.folded.first() {
            Some((
                Plan::SubqueryScan {
                    projects,
                    child,
                    level: Some(l),
                    ..
                },
                _,
            )) if *projects || shown(raw, lvl).proj.is_some_and(|p| p.2 == lvl) => {
                self.est(child, *l)
            }
            _ => self.est(raw, lvl),
        };
        let top = top || sh.lvl != lvl;
        // a query level's top node returns its exact target list
        let flags = if top || sh.exact.is_some() {
            CP_EXACT_TLIST
        } else {
            flags
        };
        let (p, lvl) = (sh.p, sh.lvl);
        if let Plan::ForeignRel {
            layout,
            outer: Some(o),
            ..
        } = p
        {
            let o = match &**o {
                Plan::Project { child, .. } if matches!(**child, Plan::Sort { .. }) => child,
                o => o,
            };
            match o {
                Plan::Sort { child, .. } => {
                    self.epq_tlists.insert(o as *const Plan, (layout, false));
                    let j = shown(child, lvl).p;
                    self.epq_tlists.insert(j as *const Plan, (layout, false));
                }
                o => {
                    let j = shown(o, lvl).p;
                    self.epq_tlists.insert(j as *const Plan, (layout, true));
                }
            }
        }
        self.cur_window.set(match p {
            Plan::WindowAgg { child, .. } => &**child,
            _ => std::ptr::null(),
        });
        if top {
            let mut inits = Vec::new();
            self.init_plans(raw, lvl, &mut inits);
            if inits
                .iter()
                .any(|s| s.plan_name.starts_with(crate::plan::planagg::PLAN_NAME))
            {
                self.minmax_levels.insert(lvl);
            }
        }
        let text = self.out.format == Format::Text;
        let (pname, sname, strategy, operation): (String, &str, Option<&str>, Option<&str>) =
            match p {
                Plan::Result { .. } | Plan::Dummy { .. } | Plan::Project { .. } => {
                    ("Result".into(), "Result", None, None)
                }
                Plan::ProjectSet { .. } => ("ProjectSet".into(), "ProjectSet", None, None),
                Plan::SeqScan { fdw: Some(f), .. } | Plan::ForeignRel { fdw: f, .. } => {
                    match f.operation {
                        Some(CmdType::Update) => (
                            "Foreign Update".into(),
                            "Foreign Scan",
                            None,
                            Some("Update"),
                        ),
                        Some(CmdType::Delete) => (
                            "Foreign Delete".into(),
                            "Foreign Scan",
                            None,
                            Some("Delete"),
                        ),
                        _ => ("Foreign Scan".into(), "Foreign Scan", None, Some("Select")),
                    }
                }
                Plan::SeqScan {
                    sample: Some(_), ..
                } => ("Sample Scan".into(), "Sample Scan", None, None),
                Plan::SeqScan { parallel: 0, .. } => ("Seq Scan".into(), "Seq Scan", None, None),
                Plan::SeqScan { .. } => ("Parallel Seq Scan".into(), "Seq Scan", None, None),
                Plan::Gather { merge, .. } if !merge.is_empty() => {
                    ("Gather Merge".into(), "Gather Merge", None, None)
                }
                Plan::Gather { .. } => ("Gather".into(), "Gather", None, None),
                Plan::IndexScan {
                    index_only: false, ..
                } => ("Index Scan".into(), "Index Scan", None, None),
                Plan::IndexScan { .. } => ("Index Only Scan".into(), "Index Only Scan", None, None),
                Plan::BitmapHeapScan { .. } => {
                    ("Bitmap Heap Scan".into(), "Bitmap Heap Scan", None, None)
                }
                Plan::TidScan { range: false, .. } => ("Tid Scan".into(), "Tid Scan", None, None),
                Plan::TidScan { parallel: 0, .. } => {
                    ("Tid Range Scan".into(), "Tid Range Scan", None, None)
                }
                Plan::TidScan { .. } => (
                    "Parallel Tid Range Scan".into(),
                    "Tid Range Scan",
                    None,
                    None,
                ),
                Plan::BitmapIndexScan { .. } => {
                    ("Bitmap Index Scan".into(), "Bitmap Index Scan", None, None)
                }
                Plan::BitmapAnd { .. } => ("BitmapAnd".into(), "BitmapAnd", None, None),
                Plan::BitmapOr { .. } => ("BitmapOr".into(), "BitmapOr", None, None),
                Plan::ValuesScan { .. } => ("Values Scan".into(), "Values Scan", None, None),
                Plan::FunctionScan { .. } if is_enr_scan(p) => (
                    "Named Tuplestore Scan".into(),
                    "Named Tuplestore Scan",
                    None,
                    None,
                ),
                Plan::FunctionScan { .. } => ("Function Scan".into(), "Function Scan", None, None),
                Plan::TableFuncScan { .. } => (
                    "Table Function Scan".into(),
                    "Table Function Scan",
                    None,
                    None,
                ),
                Plan::SubqueryScan { .. } => ("Subquery Scan".into(), "Subquery Scan", None, None),
                Plan::CteScan { .. } => ("CTE Scan".into(), "CTE Scan", None, None),
                Plan::WorkTableScan { .. } => {
                    ("WorkTable Scan".into(), "WorkTable Scan", None, None)
                }
                Plan::NestLoop { .. } => ("Nested Loop".into(), "Nested Loop", None, None),
                Plan::HashJoin { .. } => ("Hash".into(), "Hash Join", None, None),
                Plan::MergeJoin { .. } => ("Merge".into(), "Merge Join", None, None),
                Plan::Hash { .. } => ("Hash".into(), "Hash", None, None),
                Plan::Material { .. } => ("Materialize".into(), "Materialize", None, None),
                Plan::Memoize { .. } => ("Memoize".into(), "Memoize", None, None),
                Plan::Sort { presorted: 0, .. } => ("Sort".into(), "Sort", None, None),
                Plan::Sort { .. } => ("Incremental Sort".into(), "Incremental Sort", None, None),
                Plan::Limit { .. } => ("Limit".into(), "Limit", None, None),
                Plan::LockRows { .. } => ("LockRows".into(), "LockRows", None, None),
                Plan::Unique { .. } => ("Unique".into(), "Unique", None, None),
                Plan::Append { merge, .. } if !merge.is_empty() => {
                    ("Merge Append".into(), "Merge Append", None, None)
                }
                Plan::Append { .. } => ("Append".into(), "Append", None, None),
                Plan::RecursiveUnion { .. } => {
                    ("Recursive Union".into(), "Recursive Union", None, None)
                }
                Plan::WindowAgg { .. } => ("WindowAgg".into(), "WindowAgg", None, None),
                Plan::Agg { sets: Some(s), .. } => match s.strategy() {
                    "Hashed" => ("HashAggregate".into(), "Aggregate", Some("Hashed"), None),
                    "Mixed" => ("MixedAggregate".into(), "Aggregate", Some("Mixed"), None),
                    "Plain" => ("Aggregate".into(), "Aggregate", Some("Plain"), None),
                    _ => ("GroupAggregate".into(), "Aggregate", Some("Sorted"), None),
                },
                Plan::Agg { group, grouped, .. } if group.is_empty() && !grouped => {
                    ("Aggregate".into(), "Aggregate", Some("Plain"), None)
                }
                // create_group_path: grouping without aggregates
                // (GROUPING() makes it an Agg: parseCheckAggregates sets hasAggs)
                Plan::Agg {
                    aggs,
                    hashed,
                    grouping,
                    ..
                } if aggs.is_empty() && grouping.is_empty() && hashed.is_none() => {
                    ("Group".into(), "Group", None, None)
                }
                Plan::Agg {
                    hashed: Some(_), ..
                } => ("HashAggregate".into(), "Aggregate", Some("Hashed"), None),
                Plan::Agg { .. } => ("GroupAggregate".into(), "Aggregate", Some("Sorted"), None),
                Plan::SetOp {
                    hashed: Some(_), ..
                } => ("HashSetOp".into(), "SetOp", Some("Hashed"), None),
                Plan::SetOp { .. } => ("SetOp".into(), "SetOp", Some("Sorted"), None),
                Plan::ModifyTable { operation, .. } => {
                    let op = match operation {
                        CmdType::Insert => "Insert",
                        CmdType::Update => "Update",
                        CmdType::Delete => "Delete",
                        CmdType::Merge => "Merge",
                        CmdType::Select => "???",
                    };
                    (op.into(), "ModifyTable", None, Some(op))
                }
            };
        let pname = match p {
            // (a sorted split grouping without aggregates is a Group path)
            Plan::Agg { .. } if pname == "Group" => pname,
            Plan::Agg {
                split: AggSplit::Initial,
                ..
            } => format!("Partial {pname}"),
            Plan::Agg {
                split: AggSplit::Final,
                ..
            } => format!("Finalize {pname}"),
            Plan::Hash { .. }
            | Plan::HashJoin { .. }
            | Plan::Append { .. }
            | Plan::IndexScan { .. }
            | Plan::BitmapHeapScan { .. }
                if text && p.parallel_aware() =>
            {
                format!("Parallel {pname}")
            }
            _ => pname,
        };
        let async_capable = foreign_scan(p).is_some_and(|f| f.async_capable);
        let pname = match async_capable && text {
            true => format!("Async {pname}"),
            false => pname,
        };
        self.out
            .open_group("Plan", relationship.is_none().then_some("Plan"), true);
        let save_indent = self.out.indent;
        if text {
            if let Some(n) = &plan_name {
                self.out.indent_text();
                self.out.buf.push_str(n);
                self.out.buf.push('\n');
                self.out.indent += 1;
            }
            if self.out.indent > 0 {
                self.out.indent_text();
                self.out.buf.push_str("->  ");
                self.out.indent += 2;
            }
            self.out.buf.push_str(&pname);
            self.out.indent += 1;
        } else {
            self.out.text("Node Type", sname);
            if let Some(s) = strategy {
                self.out.text("Strategy", s);
            }
            if let Plan::Agg { split, .. } = p {
                let mode = match split {
                    AggSplit::Simple => "Simple",
                    AggSplit::Initial => "Partial",
                    AggSplit::Final => "Finalize",
                };
                self.out.text("Partial Mode", mode);
            }
            if let Some(o) = operation {
                self.out.text("Operation", o);
            }
            if let Some(r) = relationship {
                self.out.text("Parent Relationship", r);
            }
            if let Some(n) = &plan_name {
                self.out.text("Subplan Name", n);
            }
            let aware = p.parallel_aware();
            self.out.boolean("Parallel Aware", aware);
            self.out.boolean("Async Capable", async_capable);
        }
        // ExplainIndexScanDetails
        let idx = match p {
            Plan::IndexScan {
                index, backward, ..
            } => Some((index, *backward)),
            Plan::BitmapIndexScan { index, .. } => Some((index, false)),
            _ => None,
        };
        if let Some((index, backward)) = idx {
            let name = self
                .cat
                .rel(index.indexid)
                .map_or(String::new(), |r| r.relname.clone());
            let name = guc::quote_identifier(&name, false);
            let bitmap = matches!(p, Plan::BitmapIndexScan { .. });
            if text {
                if backward {
                    self.out.buf.push_str(" Backward");
                }
                self.out
                    .buf
                    .push_str(&format!(" {} {name}", if bitmap { "on" } else { "using" }));
            } else {
                if !bitmap {
                    let dir = if backward { "Backward" } else { "Forward" };
                    self.out.text("Scan Direction", dir);
                }
                self.out.text("Index Name", &name);
            }
        }
        self.target_rel(p, lvl);
        match p {
            Plan::NestLoop { jointype, .. }
            | Plan::HashJoin { jointype, .. }
            | Plan::MergeJoin { jointype, .. } => {
                let jt = match jointype {
                    JoinType::Inner
                    | JoinType::UniqueOuter
                    | JoinType::UniqueInner
                    | JoinType::UniqueInnerPartial => "Inner",
                    JoinType::Left => "Left",
                    JoinType::Full => "Full",
                    JoinType::Right => "Right",
                    JoinType::Semi => "Semi",
                    JoinType::Anti => "Anti",
                    JoinType::RightSemi => "Right Semi",
                    JoinType::RightAnti => "Right Anti",
                };
                if !text {
                    self.out.text("Join Type", jt);
                } else if jt != "Inner" {
                    self.out.buf.push_str(&format!(" {jt} Join"));
                } else if !matches!(p, Plan::NestLoop { .. }) {
                    self.out.buf.push_str(" Join");
                }
            }
            Plan::SetOp { op, all, .. } => {
                let cmd = match (op, all) {
                    (SetOpKind::Intersect, false) => "Intersect",
                    (SetOpKind::Intersect, true) => "Intersect All",
                    (SetOpKind::Except, false) => "Except",
                    (SetOpKind::Except, true) => "Except All",
                    _ => "???",
                };
                if text {
                    self.out.buf.push_str(&format!(" {cmd}"));
                } else {
                    self.out.text("Command", cmd);
                }
            }
            _ => {}
        }
        if self.opts.costs {
            if text {
                self.out.buf.push_str(&format!(
                    "  (cost={:.2}..{:.2} rows={:.0} width={})",
                    est.startup, est.total, est.rows, est.width
                ));
            } else {
                self.out.float("Startup Cost", None, est.startup, 2);
                self.out.float("Total Cost", None, est.total, 2);
                self.out.float("Plan Rows", None, est.rows, 0);
                self.out.integer("Plan Width", None, est.width as i64);
            }
        }
        if self.opts.analyze {
            self.show_actual(&sh);
        }
        let disabled =
            node_disabled(p, &self.enable) || self.hooks_disabled.contains(&(p as *const Plan));
        if text {
            self.out.buf.push('\n');
            if disabled {
                self.out.boolean("Disabled", true);
            }
        } else {
            self.out.boolean("Disabled", disabled);
        }
        // SubPlans used here: their outer values print as the expressions
        // computing them.
        let exprs = self.node_exprs(&sh);
        let mut sps = Vec::new();
        let mut found = Vec::new();
        for &(e, ctx, l) in &exprs {
            let mut here = Vec::new();
            subplans(e, &mut here);
            found.extend(here.into_iter().map(|sp| (sp, ctx, l)));
        }
        if self.opts.analyze {
            for &(e, ctx, l) in &exprs {
                let mut here = Vec::new();
                scan_key_subplans(e, &mut here);
                found.extend(here.into_iter().map(|sp| (sp, ctx, l)));
            }
        }
        for (sp, ctx, l) in found {
            {
                for (id, a) in sp.par_params.iter().zip(&sp.args) {
                    let s = self.referent(a, ctx, l);
                    self.params.borrow_mut().insert(*id, s);
                    self.param_refs
                        .borrow_mut()
                        .insert(*id, (a.clone(), ctx, l));
                }
                sps.push(sp);
            }
        }
        if let Plan::HashJoin {
            hashclauses, inner, ..
        } = p
        {
            let mut keys = Vec::new();
            for c in hashclauses {
                if let Expr::Op(op) = c
                    && let Some(k) = op.args.get(1)
                {
                    subplans(k, &mut keys);
                }
            }
            sps.retain(|sp| !keys.iter().any(|k| k.plan_id == sp.plan_id));
            self.hash_sps.insert(&**inner as *const Plan, keys);
        }
        if let Plan::Sort { exprs, child, .. } = p
            && !exprs.is_empty()
            && sort_computes_keys(child)
        {
            self.sort_inputs.insert(&**child as *const Plan, exprs);
            if let Some(r) = virtual_member(child) {
                self.sort_inputs.insert(r as *const Plan, exprs);
            }
        }
        if let Some(keys) = self.hash_sps.remove(&(raw as *const Plan)) {
            sps.extend(keys);
        }
        // run-time pruning's SubPlans are the Append's (its exec pruning
        // steps), shown after its members: only those no member shows
        let here = prune_subplans(p);
        if !here.is_empty() {
            let mut below = HashSet::default();
            for (c, l, _) in self.children(&sh) {
                self.subtree_subplans(c, l, self.opts.analyze, &mut below);
            }
            for sp in here.into_iter().filter(|sp| !below.contains(&sp.plan_id)) {
                for (id, a) in sp.par_params.iter().zip(&sp.args) {
                    let s = self.referent(a, p, lvl);
                    self.params.borrow_mut().insert(*id, s);
                }
                sps.push(sp);
            }
        }
        if self.opts.verbose {
            self.show_tlist(&sh, flags);
        }
        if let Plan::NestLoop {
            jointype,
            inner_unique,
            ..
        }
        | Plan::HashJoin {
            jointype,
            inner_unique,
            ..
        }
        | Plan::MergeJoin {
            jointype,
            inner_unique,
            ..
        } = p
        {
            let unique = *jointype == JoinType::UniqueInner || inner_unique.is_some();
            if !text || (self.opts.verbose && unique) {
                self.out.boolean("Inner Unique", unique);
            }
        }
        self.show_details(&sh);
        let (blocks, temp, wal) = self
            .stats_of(&sh)
            .map_or(((0, 0), (0, 0), [0; 4]), |i| (i.blocks, i.temp, i.wal));
        if self.opts.io && matches!(p, Plan::SeqScan { .. } | Plan::BitmapHeapScan { .. }) {
            show_scan_io(&mut self.out, blocks);
        }
        if self.opts.buffers {
            let t = self.ctx.guc.guc().bool("track_io_timing");
            show_buffer_usage(&mut self.out, blocks, temp, t);
        }
        if self.opts.wal {
            show_wal_usage(&mut self.out, wal);
        }
        self.show_workers(&sh);
        // explain_per_node_hook
        self.per_node_hooks(p, lvl, sh.raw, sh.folded.first().map_or(lvl, |f| f.1));
        // ExplainMissingMembers (after the hook, a property of the parent)
        if let Plan::Append { .. } = p {
            let removed = self
                .pruned
                .get(&(p as *const Plan))
                .map_or(0, |k| k.iter().filter(|k| !**k).count());
            if removed > 0 || self.out.format != Format::Text {
                self.out.integer("Subplans Removed", None, removed as i64);
            }
        }
        if let Plan::NestLoop { params, outer, .. } = p {
            for (id, e) in params {
                let s = self.referent(e, outer, lvl);
                self.params.borrow_mut().insert(*id, s);
            }
        }
        // Children: InitPlans (WITH queries first), lefttree, righttree,
        // members, then SubPlans.
        let mut kids: Vec<Kid<'a>> = Vec::new();
        if top {
            // (and those of the levels of folded Subquery Scans:
            // clean_up_removed_plan_level keeps their InitPlans)
            let levels: Vec<usize> = (sh.folded.iter().map(|&(_, l)| l)).chain([lvl]).collect();
            for &id in levels.iter().flat_map(|&l| &self.p.levels[l].ctes) {
                if self.printed.insert(usize::MAX - id) {
                    let (name, l) = &self.p.cte_info[id];
                    kids.push((
                        &self.p.ctes[id],
                        *l,
                        "InitPlan",
                        Some(format!("CTE {name}")),
                        true,
                        CP_EXACT_TLIST,
                    ));
                }
            }
            let mut inits = Vec::new();
            self.init_plans(raw, lvl, &mut inits);
            inits.extend(&self.p.levels[lvl].dead_init);
            inits.sort_by_key(|s| s.plan_id);
            for sp in inits {
                if self.printed.insert(sp.plan_id) {
                    kids.push((
                        &sp.plan,
                        sp.level,
                        "InitPlan",
                        Some(format!("InitPlan {}", sp.plan_name)),
                        true,
                        CP_EXACT_TLIST,
                    ));
                }
            }
        }
        let child_flags = self.child_flags(p, flags, lvl);
        let sort_flags = flags;
        for (i, (c, l, rel)) in self.children(&sh).into_iter().enumerate() {
            let f = child_flags.get(i).copied().unwrap_or(CP_EXACT_TLIST);
            kids.push((c, l, rel, None, l != lvl, f));
        }
        for sp in sps {
            if !is_init_plan(sp) && self.printed.insert(sp.plan_id) {
                kids.push((
                    &sp.plan,
                    sp.level,
                    "SubPlan",
                    Some(format!("SubPlan {}", sp.plan_name)),
                    true,
                    CP_EXACT_TLIST,
                ));
            }
        }
        if !kids.is_empty() {
            self.out.open_group("Plans", Some("Plans"), false);
            let saved = self.mult;
            // An unparameterized nested loop runs its inner side once per
            // outer row (ours reads it once per run of the join and replays
            // it): its loops scale by outer rows per run of the inner side,
            // not by all outer rows (that squares them under a SubPlan that
            // runs the join many times); a Material above it absorbs the
            // rescans.
            let rescan = match p {
                Plan::NestLoop {
                    params,
                    outer,
                    inner,
                    ..
                } if params.is_empty() => self.stats.as_ref().and_then(|s| {
                    let runs = s.get(inner).map_or(0.0, |i| i.nloops);
                    Some(s.get(outer)?.ntuples / runs.max(1.0))
                }),
                _ => None,
            };
            for (c, l, rel, name, top, flags) in kids {
                self.mult = match rel {
                    _ if matches!(p, Plan::Material { .. }) => 1.0,
                    "Inner" => rescan.map_or(saved, |r| r * saved),
                    _ => saved,
                };
                let nl = match p {
                    Plan::NestLoop { outer, .. } if rel == "Inner" => Some(&**outer),
                    _ => None,
                };
                if let Some(o) = nl {
                    self.nl_outer.borrow_mut().push((o, lvl));
                }
                match p {
                    Plan::Sort { exprs, child, .. }
                        if !exprs.is_empty()
                            && std::ptr::eq(c, &**child)
                            && !sort_computes_keys(child) =>
                    {
                        self.injected_result(&sh, sort_flags, exprs, c, l, flags)
                    }
                    _ => self.node(c, l, Some(rel), name, top, flags),
                }
                if nl.is_some() {
                    self.nl_outer.borrow_mut().pop();
                }
            }
            self.mult = saved;
            self.out.close_group("Plans", false);
        }
        if text {
            self.out.indent = save_indent;
        }
        self.out.close_group("Plan", true);
    }

    /// The Result stock puts between a Sort computing keys `exprs` and its
    /// input `c` that can't project (createplan.c prepare_sort_from_pathkeys
    /// -> inject_projection_plan): the Sort's columns, then the keys, at the
    /// input's cost. ponytail: no pg_overexplain plan node id of its own.
    fn injected_result(
        &mut self,
        sort: &Shown<'a>,
        sort_flags: u8,
        exprs: &'a [Expr],
        c: &'a Plan,
        lvl: usize,
        flags: u8,
    ) {
        let text = self.out.format == Format::Text;
        self.out.open_group("Plan", None, true);
        let save_indent = self.out.indent;
        if text {
            self.out.indent_text();
            self.out.buf.push_str("->  Result");
            self.out.indent += 3;
        } else {
            self.out.text("Node Type", "Result");
            self.out.text("Parent Relationship", "Outer");
            self.out.boolean("Parallel Aware", false);
            self.out.boolean("Async Capable", false);
        }
        if self.opts.costs {
            let est = self.est(c, lvl);
            if text {
                self.out.buf.push_str(&format!(
                    "  (cost={:.2}..{:.2} rows={:.0} width={})",
                    est.startup, est.total, est.rows, est.width
                ));
            } else {
                self.out.float("Startup Cost", None, est.startup, 2);
                self.out.float("Total Cost", None, est.total, 2);
                self.out.float("Plan Rows", None, est.rows, 0);
                self.out.integer("Plan Width", None, est.width as i64);
            }
        }
        if self.opts.analyze {
            self.show_actual(&shown(c, lvl));
        }
        if text {
            self.out.buf.push('\n');
        } else {
            self.out.boolean("Disabled", false);
        }
        if self.opts.verbose {
            let mut items = self.tlist_items(sort, sort_flags);
            items.truncate(items.len().saturating_sub(exprs.len()));
            let prefix = self.rtable_size > 1;
            items.extend(exprs.iter().map(|e| self.deparse(e, c, lvl, prefix, false)));
            self.out.list("Output", &items);
        }
        self.out.open_group("Plans", Some("Plans"), false);
        self.node(c, lvl, Some("Outer"), None, false, flags);
        self.out.close_group("Plans", false);
        if text {
            self.out.indent = save_indent;
        }
        self.out.close_group("Plan", true);
    }

    /// The subquery scans under `raw` (shown with `top` and `flags` as
    /// [`Self::node`] does) whose parent takes a physical target list.
    /// ponytail: not inside SubPlans and InitPlans.
    fn junk_trivial(
        &self,
        raw: &'a Plan,
        lvl: usize,
        top: bool,
        flags: u8,
        out: &mut HashSet<*const Plan>,
    ) {
        let junk = !top && flags & (CP_EXACT_TLIST | CP_SMALL_TLIST) == 0;
        let sh = shown_junk(raw, lvl, junk, junk);
        if let Some((scan @ Plan::SubqueryScan { projects: true, .. }, _)) = sh.folded.first() {
            out.insert(raw);
            // (under a projection of its columns: the scan's Vars resolve
            // through it too)
            out.insert(*scan as *const Plan);
        }
        let top = top || sh.lvl != lvl;
        let flags = if top || sh.exact.is_some() {
            CP_EXACT_TLIST
        } else {
            flags
        };
        let cf = self.child_flags(sh.p, flags, sh.lvl);
        for (i, (c, l, _)) in self.children(&sh).into_iter().enumerate() {
            let f = cf.get(i).copied().unwrap_or(CP_EXACT_TLIST);
            self.junk_trivial(c, l, l != sh.lvl, f, out);
        }
    }

    /// A Param's referent, prefixed, parenthesized unless atomic.
    fn referent(&self, e: &Expr, ctx: &'a Plan, lvl: usize) -> String {
        let s = self.deparse(e, ctx, lvl, true, false);
        match e {
            Expr::Var(_) | Expr::Aggref(_) | Expr::Param(_) => s,
            _ => format!("({s})"),
        }
    }

    /// The `create_plan_recurse` flags createplan.c plans each child of
    /// `p` (planned with `flags`) with, in [`Self::children`] order.
    fn child_flags(&self, p: &'a Plan, flags: u8, lvl: usize) -> Vec<u8> {
        // use_physical_tlist's CP_LABEL_TLIST test: the sort/group columns
        // must be distinct plain Vars (else no physical tlist below)
        let label = |child: &'a Plan, cols: Vec<usize>| {
            let mut seen = Vec::new();
            let ok =
                cols.into_iter().all(
                    |k| match out_col(child, k, lvl).as_ref().map(|c| &*c.expr) {
                        Some(Expr::Var(v)) if v.varno < RESULT_VARNO && v.varlevelsup == 0 => {
                            let k = (v.varno, v.varattno);
                            !seen.contains(&k) && {
                                seen.push(k);
                                true
                            }
                        }
                        _ => false,
                    },
                );
            if ok { CP_LABEL_TLIST } else { CP_EXACT_TLIST }
        };
        match p {
            // create_nestloop_plan
            Plan::NestLoop { .. } => vec![0, 0],
            // create_hashjoin_plan: a small outer tlist if it batches
            Plan::HashJoin { inner, .. } => {
                let i = self.est(inner, lvl);
                let batches = self.cp.hash_table_size(i.rows, i.width).1;
                vec![
                    if batches > 1.0 { CP_SMALL_TLIST } else { 0 },
                    CP_SMALL_TLIST,
                ]
            }
            // create_mergejoin_plan (its Sorts ask for small tlists below)
            Plan::MergeJoin { .. } => vec![0, 0],
            // the Hash and Material a join makes take the join's flags
            Plan::Hash { .. }
            | Plan::Material {
                for_merge: true, ..
            } => vec![flags],
            Plan::Material { .. } | Plan::Memoize { .. } | Plan::Sort { .. } => {
                vec![flags | CP_SMALL_TLIST]
            }
            Plan::Limit { .. } | Plan::LockRows { .. } => vec![flags],
            // create_gather_plan
            Plan::Gather { .. } => vec![CP_EXACT_TLIST],
            // hashed DISTINCT: every output column is a DISTINCT key (a
            // duplicate one too, which group drops as redundant)
            Plan::Agg {
                layout,
                aggs,
                child,
                ..
            } if layout.is_empty() && aggs.is_empty() => {
                vec![label(child, (0..ncols(child)).collect())]
            }
            Plan::Agg { group, child, .. } => {
                vec![label(child, group.iter().map(|k| k.col).collect())]
            }
            Plan::Unique { keys, child } => {
                vec![flags | label(child, keys.iter().map(|k| k.col).collect())]
            }
            Plan::SetOp {
                keys, left, right, ..
            } => vec![
                flags | label(left, keys.iter().map(|k| k.col).collect()),
                flags | label(right, keys.iter().map(|k| k.col).collect()),
            ],
            Plan::WindowAgg { .. } => vec![CP_LABEL_TLIST | CP_SMALL_TLIST],
            // a gating Result over an appendrel member: use_physical_tlist
            // refuses a member (not RELOPT_BASEREL), so its path's tlist
            Plan::Result { child: Some(c), .. }
                if deparse::scanrelid(shown(c, lvl).p).is_some_and(|r| {
                    (self.p.levels.get(lvl)).is_some_and(|l| l.members.contains_key(&r))
                }) =>
            {
                vec![CP_EXACT_TLIST]
            }
            // a gating Result (`create_scan_plan` resets the flags) or one
            // over a ProjectSet (`create_projection_plan`)
            Plan::Result { .. }
            | Plan::ProjectSet { .. }
            | Plan::FunctionScan { .. }
            | Plan::TableFuncScan { .. } => vec![0],
            _ => Vec::new(),
        }
    }

    /// `use_physical_tlist` and `build_physical_tlist`: a base relation
    /// scan whose parent doesn't need an exact or small target list
    /// (`flags`) returns all its columns, in order.
    fn physical_tlist(&self, sh: &Shown<'a>, flags: u8) -> Option<Vec<Expr>> {
        if flags & (CP_EXACT_TLIST | CP_SMALL_TLIST) != 0 {
            return None;
        }
        // (a projection computing expressions stays: ours computes them
        // below the node that reads them)
        if let Some((tl, ..)) = sh.proj
            && !tl.iter().all(|e| matches!(e, Expr::Var(_)))
        {
            return None;
        }
        let lvl = sh.lvl;
        let var = |rti: usize, a: i16| crate::analyze::var(rti, a, 0, -1, 0);
        let (rti, relid) = match sh.p {
            Plan::SeqScan {
                scanrelid, relid, ..
            }
            | Plan::IndexScan {
                scanrelid,
                relid,
                index_only: false,
                ..
            }
            | Plan::BitmapHeapScan {
                scanrelid, relid, ..
            }
            | Plan::TidScan {
                scanrelid, relid, ..
            } => (*scanrelid, *relid),
            Plan::IndexScan {
                scanrelid, index, ..
            } => (*scanrelid, index.indexid),
            Plan::ValuesScan {
                scanrelid, lists, ..
            } => return self.physical_cols(lvl, *scanrelid, lists.first()?.len()),
            Plan::FunctionScan {
                scanrelid,
                functions,
                ordinality,
                child: None,
                ..
            } => {
                // ponytail: a composite result type's dropped columns don't punt
                let n = functions.iter().map(|f| f.colcount).sum::<usize>() + *ordinality as usize;
                return self.physical_cols(lvl, *scanrelid, n);
            }
            Plan::TableFuncScan {
                scanrelid,
                tf,
                child: None,
                ..
            } => return self.physical_cols(lvl, *scanrelid, tf.colnames.len()),
            // (its subquery's resjunk columns too: build_physical_tlist)
            Plan::SubqueryScan {
                scanrelid,
                ncols: n,
                child,
                ..
            } => return self.physical_cols(lvl, *scanrelid, ncols(child).max(*n)),
            Plan::CteScan {
                scanrelid, ncols, ..
            }
            | Plan::WorkTableScan {
                scanrelid, ncols, ..
            } => return self.physical_cols(lvl, *scanrelid, *ncols),
            _ => return None,
        };
        // (an inheritance member: not RELOPT_BASEREL)
        if (self.p.levels.get(lvl)).is_some_and(|l| l.members.contains_key(&rti)) {
            return None;
        }
        let needed = self.reltargets.get(lvl).and_then(|r| r.get(&rti));
        // a bitmap scan returning nothing stays so
        if matches!(sh.p, Plan::BitmapHeapScan { .. }) && needed.is_none_or(|n| n.is_empty()) {
            return None;
        }
        let mut out = self.physical_cols(lvl, rti, 0)?;
        if let Plan::IndexScan {
            index_only: true, ..
        } = sh.p
        {
            // an index-only scan's: the index's columns (btree returns all)
            let ind = self.cat.index(relid)?;
            if self.cat.rel_am(relid) != catalog::typecmp::BTREE_AM || ind.indkey.contains(&0) {
                return None;
            }
            out.extend(ind.indkey.iter().map(|&a| var(rti, a)));
            return Some(out);
        }
        // VIRTUAL columns read above the scan are PlaceHolderVars in stock
        // (no physical tlist)
        let cols = self.cat.columns(relid);
        if (cols.iter())
            .any(|a| a.attgenerated == b'v' && needed.is_some_and(|n| n.contains(&a.attnum)))
        {
            return None;
        }
        // build_physical_tlist punts on dropped and missing columns: the
        // scan returns its path's target (create_scan_plan), the reltarget,
        // and the projection above keeps it (create_projection_plan)
        if cols.iter().any(|a| a.attisdropped || a.atthasmissing) {
            return Some(
                needed.map_or_else(Vec::new, |n| n.iter().map(|&a| var(rti, a)).collect()),
            );
        }
        out.extend(cols.iter().map(|a| var(rti, a.attnum)));
        Some(out)
    }

    /// The first `n` columns of range table entry `rti` as Vars, unless
    /// system columns, whole-row Vars or PlaceHolderVars evaluated at the
    /// scan are needed above it.
    fn physical_cols(&self, lvl: usize, rti: usize, n: usize) -> Option<Vec<Expr>> {
        let needed = self.reltargets.get(lvl).and_then(|r| r.get(&rti));
        let phv = self
            .p
            .levels
            .get(lvl)
            .is_some_and(|l| l.phv_rels.contains(&rti));
        if needed
            .is_some_and(|s| !s.is_empty() && phv || s.iter().any(|&a| a <= 0 || a >= PHV_ATTNO))
        {
            return None;
        }
        Some(
            (1..=n as i16)
                .map(|a| crate::analyze::var(rti, a, 0, -1, 0))
                .collect(),
        )
    }

    /// The relations a join reads (or a node returning a join's rows), for
    /// [`crate::plan::Level::attr_needed`]; `None` for any other node.
    fn join_rels(p: &Plan) -> Option<BTreeSet<usize>> {
        fn rels(p: &Plan, out: &mut BTreeSet<usize>) -> bool {
            match p {
                Plan::NestLoop { outer, inner, .. }
                | Plan::HashJoin { outer, inner, .. }
                | Plan::MergeJoin { outer, inner, .. } => rels(outer, out) && rels(inner, out),
                Plan::Hash { child, .. }
                | Plan::Material { child, .. }
                | Plan::Memoize { child, .. }
                | Plan::Sort { child, .. }
                | Plan::Gather { child, .. }
                | Plan::Unique { child, .. }
                | Plan::Project { child, .. } => rels(child, out),
                Plan::Agg {
                    layout,
                    aggs,
                    child,
                    ..
                } if layout.is_empty() && aggs.is_empty() => rels(child, out),
                Plan::Append { apprelid, .. } if *apprelid > 0 => out.insert(*apprelid) || true,
                // a foreign join (not an upper relation's scan)
                Plan::ForeignRel { relids, tlist, .. } if tlist.is_empty() => {
                    out.extend(relids);
                    true
                }
                Plan::FunctionScan { child: Some(_), .. }
                | Plan::TableFuncScan { child: Some(_), .. } => false,
                p => deparse::scanrelid(p).is_some_and(|r| out.insert(r) || true),
            }
        }
        // (down to the join)
        let mut j = p;
        loop {
            j = match j {
                Plan::Hash { child, .. }
                | Plan::Material { child, .. }
                | Plan::Memoize { child, .. }
                | Plan::Sort { child, .. }
                | Plan::Gather { child, .. }
                | Plan::Unique { child, .. }
                | Plan::Project { child, .. } => child,
                // a hashed unique-ification (create_unique_paths): the
                // input's target
                Plan::Agg {
                    layout,
                    aggs,
                    child,
                    ..
                } if layout.is_empty() && aggs.is_empty() => child,
                _ => break,
            };
        }
        if !matches!(
            j,
            Plan::NestLoop { .. } | Plan::HashJoin { .. } | Plan::MergeJoin { .. }
        ) && !matches!(j, Plan::ForeignRel { relids, tlist, .. } if tlist.is_empty() && relids.len() > 1)
        {
            return None;
        }
        let mut out = BTreeSet::new();
        rels(j, &mut out).then_some(out)
    }

    /// The order of a join's columns `keys` (`j`: the tables it scans):
    /// its relation's target list is built once, from the first pair of
    /// input relations that made it, the first one's columns, then the
    /// second's, then the PlaceHolderVars computed there (relnode.c
    /// build_join_rel, build_joinrel_tlist, add_placeholders_to_joinrel),
    /// whichever path is chosen. A stable sort of the outer-then-inner
    /// columns by the side each is on, down through the pairs.
    fn join_order(&self, lvl: usize, j: &BTreeSet<usize>, keys: &[(usize, i16)]) -> Vec<usize> {
        match self.p.levels.get(lvl) {
            Some(l) => l.join_order.order(j, keys),
            None => (0..keys.len()).collect(),
        }
    }

    /// `show_plan_tlist`.
    fn show_tlist(&mut self, sh: &Shown<'a>, flags: u8) {
        // (a direct modify's: suppressed)
        if let Plan::SeqScan { fdw: Some(f), .. } = sh.p
            && f.operation.is_some()
        {
            return;
        }
        let items = self.tlist_items(sh, flags);
        if !items.is_empty() {
            self.out.list("Output", &items);
        }
    }

    /// The items [`Self::show_tlist`] shows.
    fn tlist_items(&mut self, sh: &Shown<'a>, flags: u8) -> Vec<String> {
        let Some(&(scan, exact)) = self.epq_tlists.get(&(sh.p as *const Plan)) else {
            return self.own_tlist_items(sh, flags);
        };
        // (a foreign join's local join plan, `epq_tlists`)
        let prefix = self.rtable_size > 1;
        let cols: Vec<String> = (scan.iter())
            .map(|&(r, a)| {
                let v = crate::analyze::var(r, a, 0, -1, 0);
                self.deparse(&v, sh.p, sh.lvl, prefix, false)
            })
            .collect();
        if exact {
            return cols;
        }
        let mut items = self.own_tlist_items(sh, flags);
        for c in cols {
            if !items.contains(&c) {
                items.push(c);
            }
        }
        items
    }

    fn own_tlist_items(&mut self, sh: &Shown<'a>, flags: u8) -> Vec<String> {
        if matches!(sh.p, Plan::Append { .. } | Plan::RecursiveUnion { .. })
            || matches!(sh.p, Plan::ModifyTable { returning, .. } if returning.is_empty())
        {
            return Vec::new();
        }
        let prefix = self.rtable_size > 1;
        if let Some(tl) = self.physical_tlist(sh, flags) {
            return (tl.iter())
                .map(|e| self.deparse(e, sh.p, sh.lvl, prefix, false))
                .collect();
        }
        // a merge join's Material copies its input's tlist, a physical
        // one too (create_mergejoin_plan make_material)
        if let Plan::Material {
            for_merge: true,
            child,
            ..
        } = sh.p
        {
            let c = shown(child, sh.lvl);
            if let Some(tl) = self.physical_tlist(&c, flags) {
                return (tl.iter())
                    .map(|e| self.deparse(e, c.p, c.lvl, prefix, false))
                    .collect();
            }
        }
        let jrels = Self::join_rels(sh.p);
        // (a join only the columns needed above it: build_joinrel_tlist)
        let needed_above = |v: &Var, lvl: usize| match (&jrels, self.p.levels.get(lvl)) {
            (Some(j), Some(l)) if lvl == sh.lvl && v.varlevelsup == 0 => {
                (l.attr_needed.get(&(v.varno, v.varattno)))
                    .is_none_or(|ws| ws.iter().any(|w| w.is_empty() || !w.is_subset(j)))
            }
            _ => true,
        };
        // (a join's columns in its relation's order)
        let order = |keys: &[(usize, i16)]| match &jrels {
            Some(j) => self.join_order(sh.lvl, j, keys),
            None => (0..keys.len()).collect(),
        };
        let items: Vec<String> = match sh.proj {
            Some((tl, ctx, l)) => match sh.proj_layout {
                Some(keys) if keys.len() == tl.len() => order(keys),
                _ => (0..tl.len()).collect(),
            }
            .into_iter()
            .map(|i| &tl[i])
            .filter(|e| !matches!(e, Expr::Var(v) if !needed_above(v, l)))
            .map(|e| {
                (self.own_column(e, ctx, l, sh.p, prefix))
                    .unwrap_or_else(|| self.deparse_top(e, ctx, l, prefix))
            })
            .collect(),
            // the RETURNING list
            None if let Plan::ModifyTable {
                returning,
                operation,
                rti,
                children,
                ..
            } = sh.p =>
            {
                // (stock names the table of an INSERT's columns always)
                let prefix = prefix || *operation == CmdType::Insert;
                // the first result relation's list (set_plan_refs): an
                // inheritance tree's first member's
                (returning.iter())
                    .map(|e| match children.first() {
                        Some(c) if c.rti != *rti => {
                            let mut e = e.clone();
                            crate::plan::inherit::translate(&mut e, *rti, c);
                            self.deparse_top(&e, sh.p, sh.lvl, prefix)
                        }
                        _ => self.deparse_top(e, sh.p, sh.lvl, prefix),
                    })
                    .collect()
            }
            None if let Plan::Result {
                tlist,
                child: Some(c),
                ..
            } = sh.p =>
            {
                // a Merge Append's computed key: a reference to it
                let keys = match &**c {
                    Plan::Append { exprs, .. } => &exprs[..],
                    _ => &[],
                };
                (tlist.iter())
                    .map(|e| match keys.contains(e) {
                        true => format!("({})", self.deparse(e, c, sh.lvl, prefix, false)),
                        false => self.deparse(e, c, sh.lvl, prefix, false),
                    })
                    .collect()
            }
            // a join's PlaceHolderVars over an Append ([`shown_junk`])
            None if let Plan::Project { tlist, child, .. } = sh.p => (tlist.iter())
                .map(|e| self.deparse(e, child, sh.lvl, prefix, false))
                .collect(),
            None if let Plan::Result {
                tlist, child: None, ..
            } = sh.p =>
            {
                (tlist.iter())
                    .map(|e| self.deparse(e, sh.p, sh.lvl, prefix, false))
                    .collect()
            }
            None => {
                // a ProjectSet under a projection lists its SRFs first
                // (split_pathtarget_at_srfs)
                let n = ncols(sh.p);
                let k = match sh.p {
                    Plan::ProjectSet { srfs, .. } => srfs.len().min(n),
                    _ => 0,
                };
                // a partial scan returns its reltarget (create_gather_plan's
                // CP_EXACT_TLIST), not its filter's columns too
                let rt = match sh.p {
                    Plan::SeqScan {
                        parallel: 1..,
                        scanrelid,
                        cols,
                        ..
                    } => (self.reltargets.get(sh.lvl).copied())
                        .and_then(|m| m.get(scanrelid))
                        .map(|s| (cols, s)),
                    _ => None,
                };
                let keys = sh.p.layout();
                // (a Sort's computed keys: references to its input's, or
                // to its injected Result's)
                let extra = match sh.p {
                    Plan::Sort { exprs, child, .. } if keys.len() == n && !exprs.is_empty() => {
                        child.layout().len()..child.layout().len() + exprs.len()
                    }
                    _ => 0..0,
                };
                let mut cols = match k {
                    0 if keys.len() == n => order(&keys),
                    _ => (n - k..n).chain(0..n - k).collect(),
                }
                .into_iter()
                .filter(|&i| rt.is_none_or(|(c, s)| s.contains(&c[i])))
                .filter(|&i| !partial_passthrough(self.cat, sh.p, i))
                .chain(extra)
                .collect::<Vec<_>>();
                // a CTE or working table scan's small tlist is its
                // reltarget, in that order (build_path_tlist), a whole-row
                // Var (`usize::MAX` here) included
                // (likewise a subquery scan returning its whole row)
                let scan = pass_through_scan(sh.p);
                if let Plan::CteScan { scanrelid, .. }
                | Plan::WorkTableScan { scanrelid, .. }
                | Plan::SubqueryScan { scanrelid, .. } = scan
                    && let Some(r) = self.reltargets.get(sh.lvl).and_then(|m| m.get(scanrelid))
                    && (r.contains(&0) || !matches!(scan, Plan::SubqueryScan { .. }))
                {
                    if r.contains(&0) {
                        cols.push(usize::MAX);
                    }
                    let attno = |i: usize| if i == usize::MAX { 0 } else { i as i16 + 1 };
                    cols.sort_by_key(|&i| r.iter().position(|&a| a == attno(i)));
                }
                cols.into_iter().map(|i| (i, scan)).collect::<Vec<_>>()
            }
            .into_iter()
            .filter_map(|(i, scan)| match i {
                usize::MAX => Some(deparse::Col {
                    expr: std::borrow::Cow::Owned(crate::analyze::var(
                        deparse::scanrelid(scan)?,
                        0,
                        0,
                        -1,
                        0,
                    )),
                    ctx: scan,
                    lvl: sh.lvl,
                }),
                _ => out_col(sh.p, i, sh.lvl),
            })
            // (a scan also returns the columns only its own quals read)
            // (a qual-less subquery scan nothing reads a column of returns
            // none; ponytail: with quals, an equivalence class's columns
            // can be missing from the reltarget, so all)
            .filter(|c| match (&*c.expr, self.reltargets.get(sh.lvl)) {
                (Expr::Var(v), Some(r)) if c.lvl == sh.lvl && v.varlevelsup == 0 => {
                    match r.get(&v.varno) {
                        Some(s) => s.contains(&v.varattno),
                        None => !matches!(pass_through_scan(sh.p),
                            Plan::SubqueryScan { scanrelid, qual, .. }
                                if *scanrelid == v.varno && qual.is_empty()),
                    }
                }
                _ => true,
            })
            .filter(|c| !matches!(&*c.expr, Expr::Var(v) if !needed_above(v, c.lvl)))
            .map(|c| {
                // a Partial Agg's own states: not references
                let own_partial = matches!(
                    sh.p,
                    Plan::Agg {
                        split: AggSplit::Initial,
                        ..
                    }
                ) && matches!(&*c.expr, Expr::Var(v) if v.varno == PARTIAL_VARNO);
                // matches setrefs.c set_dummy_tlist_references: a
                // non-projecting node keeps its input's Consts as Consts
                // (not a PlaceHolderVar's: a join's Project computes those)
                fn source(p: &Plan) -> Option<&Plan> {
                    match p {
                        Plan::Sort { child, .. }
                        | Plan::Material { child, .. }
                        | Plan::Unique { child, .. }
                        | Plan::Limit { child, .. }
                        | Plan::LockRows { child, .. }
                        | Plan::Gather { child, .. }
                        | Plan::WindowAgg { child, .. } => source(child),
                        Plan::SetOp { left, .. } => source(left),
                        Plan::Result { .. } => Some(p),
                        // a partitioned table's Append with the target
                        // pushed into its members (apply_scanjoin_target_to_paths)
                        Plan::Append {
                            apprelid,
                            relid,
                            exprs,
                            ..
                        } if *apprelid > 0 && *relid != 0 && !exprs.is_empty() => Some(p),
                        _ => None,
                    }
                }
                // (in a grouping sets query a grouped constant is a
                // PlaceHolderVar, flatten_group_exprs: a reference)
                // (a WindowAgg's own key columns are references to its input)
                let own_const = !matches!(sh.p, Plan::Result { .. } | Plan::WindowAgg { .. })
                    && source(sh.p).is_some()
                    && !self.p.levels.get(c.lvl).is_some_and(|l| l.grouping_sets);
                let c = match own_const {
                    true => self.winkey_const(&c).unwrap_or(c),
                    false => c,
                };
                let own_const = own_const && matches!(&*c.expr, Expr::Const(_));
                if matches!(sh.p, Plan::ProjectSet { .. }) {
                    self.deparse_top(&c.expr, c.ctx, c.lvl, prefix)
                } else if own_const {
                    self.deparse(&c.expr, c.ctx, c.lvl, prefix, false)
                } else if own_partial {
                    let s = self.deparse(&c.expr, c.ctx, c.lvl, prefix, false);
                    match s.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
                        Some(s) => s.to_string(),
                        None => s,
                    }
                } else {
                    // (get_variable: the referent shows implicit casts)
                    self.deparse_ref(&c, prefix, true)
                }
            })
            .collect(),
        };
        let mut items = items;
        if let Some(exprs) = self.sort_inputs.get(&(sh.raw as *const Plan)) {
            // (over a folded projection: its columns as the expressions
            // computing them)
            fn subst(e: &mut Expr, keys: &[(usize, i16)], tl: &[Expr]) {
                if let Expr::Var(v) = e
                    && v.varlevelsup == 0
                    && let Some(i) = keys.iter().position(|k| *k == (v.varno, v.varattno))
                    && let Some(t) = tl.get(i)
                {
                    *e = t.clone();
                    return;
                }
                e.children_mut().for_each(|c| subst(c, keys, tl));
            }
            for e in exprs.iter() {
                let keys = sh
                    .proj_layout
                    .map_or_else(|| sh.raw.layout(), |k| k.to_vec());
                items.push(match sh.proj {
                    Some((tl, ctx, l)) if keys.len() == tl.len() => {
                        let mut e = e.clone();
                        subst(&mut e, &keys, tl);
                        self.deparse(&e, ctx, l, prefix, false)
                    }
                    _ => self.deparse(e, sh.p, sh.lvl, prefix, false),
                });
            }
        }
        items
    }

    /// The quals, keys and other details of each node type.
    /// `ExplainPrintTriggers`.
    fn triggers(&mut self) {
        self.out.open_group("Triggers", Some("Triggers"), false);
        let mut list = self
            .stats
            .as_ref()
            .map_or(Vec::new(), |s| s.trigs.borrow().clone());
        // by relation (first fired first), then trigger name
        let order: Vec<u32> = list.iter().fold(Vec::new(), |mut v, t| {
            if !v.contains(&t.relid) {
                v.push(t.relid);
            }
            v
        });
        list.sort_by_key(|t| (order.iter().position(|&r| r == t.relid), t.name.clone()));
        let show_relname = order.len() > 1;
        let text = self.out.format == Format::Text;
        for t in list {
            self.out.open_group("Trigger", None, true);
            let relname = self
                .cat
                .rel(t.relid)
                .map_or(String::new(), |r| r.relname.clone());
            let conname = (t.constraint != 0)
                .then(|| self.cat.constraint(t.constraint).map(|c| c.conname.clone()))
                .flatten();
            let ms = t.secs * 1000.0;
            if text {
                self.out.indent_text();
                let mut l = String::new();
                if self.opts.verbose || conname.is_none() {
                    l.push_str(&format!("Trigger {}", t.name));
                } else {
                    l.push_str("Trigger");
                }
                if let Some(c) = &conname {
                    l.push_str(&format!(" for constraint {c}"));
                }
                if show_relname {
                    l.push_str(&format!(" on {relname}"));
                }
                if self.opts.timing {
                    l.push_str(&format!(": time={ms:.3} calls={}\n", t.firings));
                } else {
                    l.push_str(&format!(": calls={}\n", t.firings));
                }
                self.out.buf.push_str(&l);
            } else {
                self.out.text("Trigger Name", &t.name);
                if let Some(c) = &conname {
                    self.out.text("Constraint Name", c);
                }
                self.out.text("Relation", &relname);
                if self.opts.timing {
                    self.out.float("Time", Some("ms"), ms, 3);
                }
                self.out.integer("Calls", None, t.firings as i64);
            }
            self.out.close_group("Trigger", true);
        }
        self.out.close_group("Triggers", false);
    }

    /// The statistics of the node `sh` stands for (`None`: never run).
    fn stats_of(&self, sh: &Shown<'a>) -> Option<Instr> {
        if self.mult == 0.0 {
            return None;
        }
        self.stats.as_ref()?.get(sh.raw).filter(|i| i.nloops > 0.0)
    }

    /// The statistics of the node itself, under any projection folded
    /// into it (detail lines come from there).
    fn own_stats(&self, sh: &Shown<'a>) -> Option<Instr> {
        self.stats_of(sh)?;
        self.stats.as_ref()?.get(sh.p)
    }

    /// Rows a folded node's chain (`raw` down to `p`) filtered.
    fn filtered(&self, sh: &Shown<'a>, which: u8) -> f64 {
        let Some(st) = &self.stats else { return 0.0 };
        let (mut cur, mut sum) = (sh.raw, 0.0);
        loop {
            if let Some(i) = st.get(cur) {
                sum += if which == 2 {
                    i.nfiltered2
                } else {
                    i.nfiltered1
                };
            }
            if std::ptr::eq(cur, sh.p) {
                return sum;
            }
            cur = match cur {
                Plan::Result { child: Some(c), .. } | Plan::SubqueryScan { child: c, .. } => c,
                Plan::Append { children, .. } if children.len() == 1 => &children[0],
                _ => return sum,
            };
        }
    }

    /// `show_instrumentation_count`.
    fn show_count(&mut self, label: &str, which: u8, sh: &Shown<'a>) {
        if !self.opts.analyze {
            return;
        }
        let v = match self.stats_of(sh) {
            Some(i) => self.filtered(sh, which) / i.nloops,
            None => 0.0,
        };
        if v > 0.0 || self.out.format != Format::Text {
            self.out.float(label, None, v, 0);
        }
    }

    /// `show_material_info` and friends: the tuplestore's size.
    fn show_storage(&mut self, sh: &Shown<'a>) {
        if !self.opts.analyze {
            return;
        }
        if let Some(Extra::Storage { disk, bytes }) = self.own_stats(sh).map(|i| i.extra) {
            self.show_storage_info(disk, bytes);
        }
    }

    fn show_storage_info(&mut self, disk: bool, bytes: i64) {
        let kb = (bytes + 1023) / 1024;
        let kind = if disk { "Disk" } else { "Memory" };
        if self.out.format == Format::Text {
            self.out.indent_text();
            self.out
                .buf
                .push_str(&format!("Storage: {kind}  Maximum Storage: {kb}kB\n"));
        } else {
            self.out.text("Storage", kind);
            self.out.integer("Maximum Storage", Some("kB"), kb);
        }
    }

    /// `show_memoize_info`.
    fn show_memoize_info(&mut self, p: &'a Plan, sh: &Shown<'a>, lvl: usize) {
        let Plan::Memoize {
            keys,
            binary,
            calls,
            ndistinct,
            entries,
            hit_ratio,
            ..
        } = p
        else {
            return;
        };
        let prefix = self.rtable_size > 1 || self.opts.verbose;
        // (the keys are the nested loop's parameters: its outer side's)
        let ctx = match self.nl_outer.borrow().last() {
            Some(&(o, l)) if l == lvl => o,
            _ => p,
        };
        let k: Vec<String> = (keys.iter())
            .map(|e| self.deparse(e, ctx, lvl, prefix, false))
            .collect();
        self.out.text("Cache Key", &k.join(", "));
        self.out
            .text("Cache Mode", if *binary { "binary" } else { "logical" });
        if self.opts.costs {
            if self.out.format == Format::Text {
                self.out.indent_text();
                self.out.buf.push_str(&format!(
                    "Estimates: capacity={entries} distinct keys={ndistinct:.0} lookups={calls:.0} hit percent={:.2}%\n",
                    hit_ratio * 100.0
                ));
            } else {
                self.out
                    .integer("Estimated Capacity", None, *entries as i64);
                self.out
                    .float("Estimated Distinct Lookup Keys", None, *ndistinct, 0);
                self.out.float("Estimated Lookups", None, *calls, 0);
                self.out
                    .float("Estimated Hit Percent", None, hit_ratio * 100.0, 2);
            }
        }
        if !self.opts.analyze {
            return;
        }
        let Some(Extra::Memoize {
            hits,
            misses,
            evictions,
            overflows,
            peak_bytes,
        }) = self.own_stats(sh).map(|i| i.extra)
        else {
            return;
        };
        if misses == 0 {
            return;
        }
        let kb = peak_bytes.div_ceil(1024);
        if self.out.format == Format::Text {
            self.out.indent_text();
            self.out.buf.push_str(&format!(
                "Hits: {hits}  Misses: {misses}  Evictions: {evictions}  Overflows: {overflows}  Memory Usage: {kb}kB\n"
            ));
        } else {
            self.out.integer("Cache Hits", None, hits as i64);
            self.out.integer("Cache Misses", None, misses as i64);
            self.out.integer("Cache Evictions", None, evictions as i64);
            self.out.integer("Cache Overflows", None, overflows as i64);
            self.out.integer("Peak Memory Usage", Some("kB"), kb as i64);
        }
    }

    /// `show_hash_info`.
    fn show_hash_info(&mut self, sh: &Shown<'a>) {
        let Some(Extra::Hash {
            buckets,
            buckets_orig,
            batches,
            batches_orig,
            kb,
        }) = self.own_stats(sh).map(|i| i.extra)
        else {
            return;
        };
        if self.out.format == Format::Text {
            self.out.indent_text();
            if (buckets, batches) != (buckets_orig, batches_orig) {
                self.out.buf.push_str(&format!(
                    "Buckets: {buckets} (originally {buckets_orig})  Batches: {batches} (originally {batches_orig})  Memory Usage: {kb}kB\n"
                ));
            } else {
                self.out.buf.push_str(&format!(
                    "Buckets: {buckets}  Batches: {batches}  Memory Usage: {kb}kB\n"
                ));
            }
        } else {
            self.out.integer("Hash Buckets", None, buckets as i64);
            self.out
                .integer("Original Hash Buckets", None, buckets_orig as i64);
            self.out.integer("Hash Batches", None, batches as i64);
            self.out
                .integer("Original Hash Batches", None, batches_orig as i64);
            self.out.integer("Peak Memory Usage", Some("kB"), kb as i64);
        }
    }

    /// What each parallel worker did of the node: VERBOSE's `actual`
    /// line and buffers, and its sort (ExplainNode's per-worker details,
    /// `show_sort_info`, ExplainOpenWorker / ExplainFlushWorkersState).
    // matches src/backend/commands/explain.c ExplainOpenWorker, ExplainCloseWorker
    fn show_workers(&mut self, sh: &Shown<'a>) {
        let Some(i) = self.own_stats(sh) else { return };
        if i.workers.is_empty() {
            return;
        }
        let text = self.out.format == Format::Text;
        let verbose = self.opts.verbose;
        self.out.open_group("Workers", Some("Workers"), false);
        for (n, w) in i.workers.iter().enumerate() {
            let ran = w.nloops > 0.0;
            let sort = match &w.extra {
                Extra::Sort {
                    method,
                    space_type,
                    kb,
                } => Some((*method, *space_type, *kb)),
                _ => None,
            };
            // show_hashagg_info: workers that did nothing show nothing
            let hashagg = match w.extra {
                Extra::HashAgg {
                    batches,
                    kb,
                    disk_kb,
                } if kb > 0 && self.opts.analyze => Some((batches, kb, disk_kb)),
                _ => None,
            };
            if !(verbose && ran) && sort.is_none() && hashagg.is_none() {
                continue;
            }
            self.out.open_group("Worker", None, true);
            let start = self.out.buf.len();
            if text {
                self.out.indent_text();
                self.out.buf.push_str(&format!("Worker {n}:  "));
                self.out.indent += 1;
            } else {
                self.out.integer("Worker Number", None, n as i64);
            }
            if verbose && ran {
                let nl = w.nloops;
                let (su, tot) = (w.startup * 1000.0 / nl, w.total * 1000.0 / nl);
                let rows = w.ntuples / nl;
                if text {
                    self.out.indent_text();
                    self.out.buf.push_str("actual ");
                    if self.opts.timing {
                        self.out.buf.push_str(&format!("time={su:.3}..{tot:.3} "));
                    }
                    self.out
                        .buf
                        .push_str(&format!("rows={rows:.2} loops={nl:.0}\n"));
                } else {
                    if self.opts.timing {
                        self.out.float("Actual Startup Time", Some("ms"), su, 3);
                        self.out.float("Actual Total Time", Some("ms"), tot, 3);
                    }
                    self.out.float("Actual Rows", None, rows, 2);
                    self.out.float("Actual Loops", None, nl, 0);
                }
            }
            if let Some((batches, kb, disk_kb)) = hashagg {
                if text {
                    self.out.indent_text();
                    let mut l = format!("Batches: {batches}  Memory Usage: {kb}kB");
                    if batches > 1 {
                        l.push_str(&format!("  Disk Usage: {disk_kb}kB"));
                    }
                    self.out.buf.push_str(&l);
                    self.out.buf.push('\n');
                } else {
                    self.out.integer("HashAgg Batches", None, batches as i64);
                    self.out.integer("Peak Memory Usage", Some("kB"), kb as i64);
                    self.out.integer("Disk Usage", Some("kB"), disk_kb as i64);
                }
            }
            if let Some((method, space_type, kb)) = sort {
                if text {
                    self.out.indent_text();
                    self.out
                        .buf
                        .push_str(&format!("Sort Method: {method}  {space_type}: {kb}kB\n"));
                } else {
                    self.out.text("Sort Method", method);
                    self.out.integer("Sort Space Used", Some("kB"), kb as i64);
                    self.out.text("Sort Space Type", space_type);
                }
            }
            if self.opts.buffers && verbose && ran {
                let t = self.ctx.guc.guc().bool("track_io_timing");
                show_buffer_usage(&mut self.out, w.blocks, w.temp, t);
            }
            if text {
                // (no line of its own: drop the "Worker N:" prefix)
                while self.out.buf.len() > start && !self.out.buf.ends_with('\n') {
                    self.out.buf.pop();
                }
                self.out.indent -= 1;
            }
            self.out.close_group("Worker", true);
        }
        self.out.close_group("Workers", false);
    }

    /// ` (actual time=.. rows=.. loops=..)` or ` (never executed)`.
    fn show_actual(&mut self, sh: &Shown<'a>) {
        let timing = self.opts.timing;
        let text = self.out.format == Format::Text;
        match self.stats_of(sh) {
            Some(i) => {
                let n = i.nloops;
                let (su, tot) = (i.startup * 1000.0 / n, i.total * 1000.0 / n);
                let (rows, loops) = (i.ntuples / n, n * self.mult);
                if text {
                    let t = if timing {
                        format!("time={su:.3}..{tot:.3} ")
                    } else {
                        String::new()
                    };
                    self.out
                        .buf
                        .push_str(&format!(" (actual {t}rows={rows:.2} loops={loops:.0})"));
                } else {
                    if timing {
                        self.out.float("Actual Startup Time", Some("ms"), su, 3);
                        self.out.float("Actual Total Time", Some("ms"), tot, 3);
                    }
                    self.out.float("Actual Rows", None, rows, 2);
                    self.out.float("Actual Loops", None, loops, 0);
                }
            }
            None if text => self.out.buf.push_str(" (never executed)"),
            None => {
                if timing {
                    self.out.float("Actual Startup Time", Some("ms"), 0.0, 3);
                    self.out.float("Actual Total Time", Some("ms"), 0.0, 3);
                }
                self.out.float("Actual Rows", None, 0.0, 0);
                self.out.float("Actual Loops", None, 0.0, 0);
            }
        }
    }

    /// `ExplainForeignModify` of result relation `relid` of ModifyTable `p`.
    fn fdw_modify_info(&mut self, p: &Plan, relid: storage::Oid) {
        let Plan::ModifyTable {
            fdw_modify, child, ..
        } = p
        else {
            return;
        };
        let mut direct = Vec::new();
        crate::fdw::direct_members(child, &mut direct);
        if direct.contains(&relid) {
            return;
        }
        if let Some((_, private)) = fdw_modify.iter().find(|f| f.0 == relid)
            && let Ok(r) = crate::fdw::routine_by_relid(self.cat, relid)
        {
            let scan = crate::nodes::ForeignScan {
                private: private.clone(),
                exprs: Vec::new(),
                operation: None,
                remote: Vec::new(),
                cost: None,
                sorted: false,
                keys: Vec::new(),
                lock: "",
                async_capable: false,
                attrs: Vec::new(),
                user: 0,
                names: Vec::new(),
            };
            self.ext_fdw_explain(r, relid, &scan, true, &|_| (0, String::new()));
        }
    }

    fn show_details(&mut self, sh: &Shown<'a>) {
        let (p, lvl) = (sh.p, sh.lvl);
        let upper = self.rtable_size > 1 || self.opts.verbose;
        let own = |es: &'a [Expr]| -> Vec<At<'a>> { es.iter().map(|e| (e, p, lvl)).collect() };
        let merged = sh.quals.clone();
        // show_modifytable_info: INSERT ... ON CONFLICT
        if let Plan::ModifyTable {
            on_conflict: Some(oc),
            ..
        } = p
        {
            self.out.text(
                "Conflict Resolution",
                match (oc.action, oc.lock_strength) {
                    (crate::nodes::OnConflictKind::Nothing, _) => "NOTHING",
                    (crate::nodes::OnConflictKind::Update, _) => "UPDATE",
                    (_, 0) => "SELECT",
                    (_, 1) => "SELECT FOR KEY SHARE",
                    (_, 2) => "SELECT FOR SHARE",
                    (_, 3) => "SELECT FOR NO KEY UPDATE",
                    (_, _) => "SELECT FOR UPDATE",
                },
            );
            if !oc.arbiters.is_empty() {
                let names: Vec<String> = (oc.arbiters.iter())
                    .map(|o| {
                        self.cat
                            .rel(*o)
                            .map_or(String::new(), |r| r.relname.clone())
                    })
                    .collect();
                self.out.list("Conflict Arbiter Indexes", &names);
            }
            if let Some(w) = &oc.where_clause {
                self.show_qual("Conflict Filter", &[(w, p, lvl)], upper);
            }
        }
        match p {
            Plan::SeqScan { qual, .. }
            | Plan::ForeignRel { qual, .. }
            | Plan::ValuesScan { qual, .. }
            | Plan::CteScan { qual, .. }
            | Plan::WorkTableScan { qual, .. }
            | Plan::FunctionScan { qual, .. }
            | Plan::TableFuncScan { qual, .. }
            | Plan::SubqueryScan { qual, .. } => {
                // show_tablesample
                if let Plan::SeqScan {
                    sample: Some(ts), ..
                } = p
                {
                    let prefix = self.rtable_size > 1;
                    let method = self
                        .cat
                        .proc(ts.tsmhandler)
                        .map_or_else(String::new, |f| f.proname.clone());
                    let params: Vec<String> = ts
                        .args
                        .iter()
                        .map(|a| self.deparse(a, p, lvl, prefix, false))
                        .collect();
                    let rep = ts
                        .repeatable
                        .as_ref()
                        .map(|r| self.deparse(r, p, lvl, prefix, false));
                    if self.out.format == Format::Text {
                        self.out.indent_text();
                        let mut s = format!("Sampling: {method} ({})", params.join(", "));
                        if let Some(r) = &rep {
                            s.push_str(&format!(" REPEATABLE ({r})"));
                        }
                        s.push('\n');
                        self.out.buf.push_str(&s);
                    } else {
                        self.out.text("Sampling Method", &method);
                        self.out.list("Sampling Parameters", &params);
                        if let Some(r) = &rep {
                            self.out.text("Repeatable Seed", r);
                        }
                    }
                }
                if let Plan::TableFuncScan { tf, .. } = p
                    && self.opts.verbose
                {
                    let mut s = String::new();
                    self.json_table(&mut s, tf, p, lvl);
                    self.out.text("Table Function Call", &s);
                }
                if let Plan::FunctionScan { functions, .. } = p
                    && self.opts.verbose
                    && !is_enr_scan(p)
                {
                    let fs: Vec<String> = functions
                        .iter()
                        .map(|f| self.deparse(&f.funcexpr, p, lvl, true, false))
                        .collect();
                    self.out.text("Function Call", &fs.join(", "));
                }
                let prefix = matches!(p, Plan::SubqueryScan { .. }) || self.opts.verbose;
                let mut q = own(qual);
                q.extend(merged);
                self.show_qual("Filter", &q, prefix);
                if !q.is_empty() {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
                // show_foreignscan_info: ExplainForeignScan
                if let Plan::SeqScan {
                    relid,
                    fdw: Some(scan),
                    ..
                }
                | Plan::ForeignRel {
                    relid, fdw: scan, ..
                } = p
                    && let Ok(r) = crate::fdw::routine_by_relid(self.cat, *relid)
                {
                    let names = |rti: usize| {
                        let rte = self.p.levels[lvl].rtes().get(rti.wrapping_sub(1));
                        let refname = (self.names.get(&(lvl, rti)).cloned())
                            .or_else(|| rte.and_then(|r| r.refname.clone()))
                            .unwrap_or_default();
                        (rte.map_or(0, |r| r.relid), refname)
                    };
                    let rtes: Vec<(storage::Oid, String)> =
                        (1..=self.p.levels[lvl].rtes().len()).map(names).collect();
                    self.ext_fdw_explain(r, *relid, scan, false, &|rti| {
                        rtes.get(rti.wrapping_sub(1)).cloned().unwrap_or_default()
                    });
                }
                if let Plan::CteScan { cte, .. } = p
                    && self.opts.analyze
                    && let Some((disk, bytes)) =
                        (self.stats.as_ref()).and_then(|s| s.ctes.borrow().get(cte).copied())
                {
                    // show_ctescan_info: the store exists, run or not
                    self.show_storage_info(disk, bytes);
                }
            }
            Plan::IndexScan {
                qual,
                index,
                index_only,
                ..
            } => {
                let prefix = self.opts.verbose;
                if *index_only {
                    let mut ix = self.index_exprs.borrow_mut();
                    for (_, e) in index.quals.iter().chain(&index.orderbys) {
                        let ops: &[Expr] = match e {
                            Expr::Op(o) => &o.args[..1],
                            Expr::ScalarArrayOp(o) => &o.args[..1],
                            Expr::NullTest(n) => std::slice::from_ref(&*n.arg),
                            Expr::RowCompare(r) => &r.largs,
                            _ => &[],
                        };
                        // (and a relabeled column: setrefs' indexqual has
                        // the bare column, fix_indexqual_operand)
                        ix.extend(
                            ops.iter()
                                .filter(|o| !matches!(o, Expr::Var(_)))
                                .map(|o| o as *const Expr),
                        );
                    }
                }
                let iq: Vec<At<'a>> = index.quals.iter().map(|(_, e)| (e, p, lvl)).collect();
                self.show_qual_sorted("Index Cond", &iq, prefix, false);
                if !iq.is_empty() {
                    self.show_count("Rows Removed by Index Recheck", 2, sh);
                }
                let ob: Vec<At<'a>> = index.orderbys.iter().map(|(_, e)| (e, p, lvl)).collect();
                self.show_qual_sorted("Order By", &ob, prefix, false);
                let mut q = own(qual);
                q.extend(merged);
                self.show_qual("Filter", &q, prefix);
                if !q.is_empty() {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
                if self.opts.analyze {
                    let st = self.own_stats(sh);
                    if matches!(
                        p,
                        Plan::IndexScan {
                            index_only: true,
                            ..
                        }
                    ) {
                        let f = st.as_ref().map_or(0.0, |i| i.heap_fetches);
                        self.out.float("Heap Fetches", None, f, 0);
                    }
                    let n = st.map_or(0.0, |i| i.searches);
                    self.out.float("Index Searches", None, n, 0);
                }
            }
            Plan::BitmapIndexScan { index, .. } => {
                let iq: Vec<At<'a>> = index.quals.iter().map(|(_, e)| (e, p, lvl)).collect();
                self.show_qual_sorted("Index Cond", &iq, self.opts.verbose, false);
                if self.opts.analyze {
                    let n = self.own_stats(sh).map_or(0.0, |i| i.searches);
                    self.out.float("Index Searches", None, n, 0);
                }
            }
            Plan::TidScan { qual, tidcond, .. } => {
                let prefix = self.opts.verbose;
                self.show_qual_sorted("TID Cond", &[(tidcond, p, lvl)], prefix, false);
                let mut q = own(qual);
                q.extend(merged);
                self.show_qual("Filter", &q, prefix);
                if !q.is_empty() {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
            }
            Plan::BitmapHeapScan { qual, recheck, .. } => {
                let prefix = self.opts.verbose;
                self.show_qual_sorted("Recheck Cond", &own(recheck), prefix, false);
                if !recheck.is_empty() {
                    self.show_count("Rows Removed by Index Recheck", 2, sh);
                }
                let mut q = own(qual);
                q.extend(merged);
                self.show_qual("Filter", &q, prefix);
                if !q.is_empty() {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
                // show_tidbitmap_info
                if self.opts.analyze {
                    // the leader's own pages, then each worker's
                    // (ponytail: no "Worker N:" groups under VERBOSE)
                    let i = self.own_stats(sh).unwrap_or_default();
                    let w = |f: fn(&Instr) -> f64| i.workers.iter().map(f).sum::<f64>();
                    let mut all = vec![(
                        i.exact_pages - w(|w| w.exact_pages),
                        i.lossy_pages - w(|w| w.lossy_pages),
                    )];
                    let text = self.out.format == Format::Text;
                    all.extend((i.workers.iter()).map(|w| (w.exact_pages, w.lossy_pages)));
                    for (n, (pages, lossy)) in all.into_iter().enumerate() {
                        if !text && n == 0 {
                            self.out.float("Exact Heap Blocks", None, pages, 0);
                            self.out.float("Lossy Heap Blocks", None, lossy, 0);
                        } else if text && (pages > 0.0 || lossy > 0.0) {
                            self.out.indent_text();
                            self.out.buf.push_str("Heap Blocks:");
                            if pages > 0.0 {
                                self.out.buf.push_str(&format!(" exact={pages:.0}"));
                            }
                            if lossy > 0.0 {
                                self.out.buf.push_str(&format!(" lossy={lossy:.0}"));
                            }
                            self.out.buf.push('\n');
                        }
                    }
                }
            }
            Plan::ProjectSet { qual, .. } => {
                let mut q = own(qual);
                q.extend(merged);
                self.show_qual("Filter", &q, upper);
                if !q.is_empty() {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
            }
            Plan::NestLoop {
                jointype,
                joinqual,
                qual,
                ..
            } => {
                let mut jq = own(joinqual);
                let mut fq = own(qual);
                if is_inner(*jointype) {
                    jq.extend(merged);
                } else {
                    fq.extend(merged);
                }
                self.show_qual("Join Filter", &jq, upper);
                if !jq.is_empty() {
                    self.show_count("Rows Removed by Join Filter", 1, sh);
                }
                self.show_qual("Filter", &fq, upper);
                if !fq.is_empty() {
                    self.show_count("Rows Removed by Filter", 2, sh);
                }
            }
            Plan::HashJoin {
                jointype,
                hashclauses: conds,
                joinqual,
                qual,
                ..
            }
            | Plan::MergeJoin {
                jointype,
                mergeclauses: conds,
                joinqual,
                qual,
                ..
            } => {
                let mut jq = own(joinqual);
                let mut fq = own(qual);
                if is_inner(*jointype) {
                    jq.extend(merged);
                } else {
                    fq.extend(merged);
                }
                if let Plan::MergeJoin { outer, inner, .. } = p {
                    self.show_merge_cond(conds, p, [outer, inner], lvl, upper);
                } else {
                    self.show_qual_sorted("Hash Cond", &own(conds), upper, false);
                }
                self.show_qual("Join Filter", &jq, upper);
                if !jq.is_empty() {
                    self.show_count("Rows Removed by Join Filter", 1, sh);
                }
                self.show_qual("Filter", &fq, upper);
                if !fq.is_empty() {
                    self.show_count("Rows Removed by Filter", 2, sh);
                }
            }
            Plan::Hash { .. } => self.show_hash_info(sh),
            Plan::Gather {
                workers,
                single_copy,
                merge,
                ..
            } => {
                self.show_qual("Filter", &merged, upper);
                if !merged.is_empty() {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
                self.out.integer("Workers Planned", None, *workers as i64);
                if self.opts.analyze {
                    let n = self.own_stats(sh).map_or(0, |i| i.launched);
                    self.out.integer("Workers Launched", None, n as i64);
                }
                if merge.is_empty() && (*single_copy || self.out.format != Format::Text) {
                    self.out.boolean("Single Copy", *single_copy);
                }
            }
            Plan::Material { .. } | Plan::RecursiveUnion { .. } => self.show_storage(sh),
            Plan::Memoize { .. } => self.show_memoize_info(p, sh, lvl),
            Plan::Sort {
                keys, presorted, ..
            } => {
                let k = self.keys(p, lvl, keys.iter().map(|k| (k.col, Some(k))));
                self.out.list("Sort Key", &k);
                if *presorted > 0 {
                    // show_incremental_sort_keys: no sort operators
                    let pk = keys[..*presorted].iter().map(|k| (k.col, None));
                    let pk = self.keys(p, lvl, pk);
                    self.out.list("Presorted Key", &pk);
                    if let Some(Extra::IncSort { full, prefix }) =
                        self.own_stats(sh).map(|i| i.extra)
                        && full.count > 0
                    {
                        // show_incremental_sort_info
                        self.incsort_group(&full, "Full-sort");
                        if prefix.count > 0 {
                            self.incsort_group(&prefix, "Pre-sorted");
                        }
                    }
                }
                if let Some(Extra::Sort {
                    method,
                    space_type,
                    kb,
                }) = self.own_stats(sh).map(|i| i.extra)
                {
                    if self.out.format == Format::Text {
                        self.out.indent_text();
                        self.out
                            .buf
                            .push_str(&format!("Sort Method: {method}  {space_type}: {kb}kB\n"));
                    } else {
                        self.out.text("Sort Method", method);
                        self.out.integer("Sort Space Used", Some("kB"), kb as i64);
                        self.out.text("Sort Space Type", space_type);
                    }
                }
            }
            Plan::Agg {
                group,
                hashed,
                sets,
                child,
                ..
            } => {
                if let Some(s) = sets {
                    self.grouping_sets(s, child, lvl);
                } else if !group.is_empty() {
                    let mut k = self.keys(child, lvl, group.iter().map(|k| (k.col, None)));
                    // a key grouped under another collation than its column's
                    // (semi-join unique-ification) is a RelabelType
                    for (s, g) in k.iter_mut().zip(group) {
                        if let Some(coll) = g.collation.filter(|&c| c != 0)
                            && let Some(c) = out_col(child, g.col, lvl)
                            && let Expr::Var(v) = &*c.expr
                            && let Some((t, m, ac)) = self.scan_col(v, c.ctx, c.lvl)
                            && ac != 0
                            && ac != coll
                        {
                            *s = format!("({s})::{}", self.type_name(t, m));
                        }
                    }
                    self.out.list("Group Key", &k);
                }
                let has_qual = !merged.is_empty();
                self.show_qual("Filter", &merged, upper);
                // show_hashagg_info
                let hashed = hashed.as_ref().or_else(|| {
                    sets.as_ref()
                        .and_then(|s| s.rollups.iter().find_map(|r| r.hashed.as_ref()))
                });
                let planned = hashed.filter(|_| self.opts.costs).map(|h| h.partitions);
                let stats = match self.own_stats(sh).map(|i| i.extra) {
                    Some(Extra::HashAgg {
                        batches,
                        kb,
                        disk_kb,
                    }) if hashed.is_some() && self.opts.analyze => Some((batches, kb, disk_kb)),
                    _ => None,
                };
                if self.out.format == Format::Text {
                    let mut l = String::new();
                    if let Some(n) = planned.filter(|&n| n > 0) {
                        l = format!("Planned Partitions: {n}");
                    }
                    if let Some((batches, kb, disk_kb)) = stats {
                        if !l.is_empty() {
                            l.push_str("  ");
                        }
                        l.push_str(&format!("Batches: {batches}  Memory Usage: {kb}kB"));
                        if batches > 1 {
                            l.push_str(&format!("  Disk Usage: {disk_kb}kB"));
                        }
                    }
                    if !l.is_empty() {
                        self.out.indent_text();
                        self.out.buf.push_str(&l);
                        self.out.buf.push('\n');
                    }
                } else {
                    if let Some(n) = planned {
                        self.out.integer("Planned Partitions", None, n as i64);
                    }
                    if let Some((batches, kb, disk_kb)) = stats {
                        self.out.integer("HashAgg Batches", None, batches as i64);
                        self.out.integer("Peak Memory Usage", Some("kB"), kb as i64);
                        self.out.integer("Disk Usage", Some("kB"), disk_kb as i64);
                    }
                }
                if has_qual {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
            }
            Plan::WindowAgg {
                clause,
                partition,
                order,
                child,
                run_condition,
                qual,
                ..
            } => {
                let mut w = format!(
                    "{} AS (",
                    guc::quote_identifier(&self.window_name(clause.winref), false)
                );
                if !partition.is_empty() {
                    w.push_str("PARTITION BY ");
                    w.push_str(&self.window_keys(child, lvl, partition));
                }
                if !order.is_empty() {
                    if !partition.is_empty() {
                        w.push(' ');
                    }
                    w.push_str("ORDER BY ");
                    w.push_str(&self.window_keys(child, lvl, order));
                }
                let f = self.frame_options(clause, p, lvl, upper);
                if !f.is_empty() {
                    if !partition.is_empty() || !order.is_empty() {
                        w.push(' ');
                    }
                    w.push_str(&f);
                }
                w.push(')');
                self.out.text("Window", &w);
                self.show_qual("Run Condition", &own(run_condition), upper);
                let mut merged = merged;
                merged.extend(own(qual));
                let has_qual = !merged.is_empty();
                self.show_qual("Filter", &merged, upper);
                if has_qual {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
                self.show_storage(sh);
            }
            // show_merge_append_keys, ExplainMissingMembers
            Plan::Append { merge, .. } => {
                if !merge.is_empty() {
                    let k = self.keys(p, lvl, merge.iter().map(|k| (k.col, Some(k))));
                    self.out.list("Sort Key", &k);
                }
            }
            // show_modifytable_info: the target tables of an inherited
            // UPDATE/DELETE, those initial pruning left (labeltargets;
            // matches nodeModifyTable.c ExecInitModifyTable's es_unpruned_relids).
            Plan::ModifyTable {
                operation,
                children,
                ..
            } if children
                .iter()
                .any(|c| !self.pruned_rtis.contains(&(lvl, c.rti))) =>
            {
                let op = match operation {
                    CmdType::Update => "Update",
                    CmdType::Delete => "Delete",
                    CmdType::Merge => "Merge",
                    _ => "Insert",
                };
                self.out
                    .open_group("Target Tables", Some("Target Tables"), false);
                let kept: Vec<&InhChild> = (children.iter())
                    .filter(|c| !self.pruned_rtis.contains(&(lvl, c.rti)))
                    .collect();
                for c in kept {
                    self.out.open_group("Target Table", None, true);
                    let text = self.out.format == Format::Text;
                    let foreign = self.cat.rel(c.relid).is_some_and(|r| r.relkind == b'f');
                    if text {
                        self.out.indent_text();
                        if foreign {
                            self.out.buf.push_str("Foreign ");
                        }
                        self.out.buf.push_str(op);
                    }
                    let target = Plan::SeqScan {
                        parallel: 0,
                        scanrelid: c.rti,
                        relid: c.relid,
                        cols: Vec::new(),
                        qual_only: 0,
                        qual: Vec::new(),
                        sample: None,
                        fdw: None,
                    };
                    self.target_rel(&target, lvl);
                    if text {
                        self.out.buf.push('\n');
                        self.out.indent += 1;
                    }
                    self.fdw_modify_info(p, c.relid);
                    if text {
                        self.out.indent -= 1;
                    }
                    self.out.close_group("Target Table", true);
                }
                self.out.close_group("Target Tables", false);
            }
            // ExplainForeignModify of the one (unlabeled) target
            Plan::ModifyTable { relid, .. } => self.fdw_modify_info(p, *relid),
            Plan::Dummy {
                relids,
                upper: setop,
                ..
            } => {
                // show_result_replacement_info
                let names: Vec<&str> = (relids.iter())
                    .filter_map(|&r| self.names.get(&(lvl, r)).map(String::as_str))
                    .collect();
                let kind = match (setop, names.len() > 1) {
                    (true, _) => "Aggregate",
                    (false, true) => "Join",
                    (false, false) => "Scan",
                };
                self.out
                    .text("Replaces", &format!("{kind} on {}", names.join(", ")));
                self.out.text("One-Time Filter", "false");
                let has_qual = !merged.is_empty();
                self.show_qual("Filter", &merged, upper);
                if has_qual {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
            }
            Plan::Result { qual, .. } => {
                let minmax = matches!(p, Plan::Result { child: None, .. })
                    && self.minmax_levels.contains(&sh.lvl);
                if minmax {
                    self.out.text("Replaces", "MinMaxAggregate");
                } else if matches!(p, Plan::Result { child: None, .. })
                    && self.p.levels[sh.lvl].degenerate_group
                {
                    // show_result_replacement_info, RESULT_TYPE_UPPER
                    self.out.text("Replaces", "Aggregate");
                }
                // create_minmaxagg_plan: HAVING is the resconstantqual
                let (one, rest): (Vec<At<'a>>, Vec<At<'a>>) = own(qual)
                    .into_iter()
                    .partition(|(e, _, _)| minmax || !has_vars(e));
                self.show_qual("One-Time Filter", &one, upper);
                let mut f = rest;
                f.extend(merged);
                self.show_qual("Filter", &f, upper);
                if !f.is_empty() {
                    self.show_count("Rows Removed by Filter", 1, sh);
                }
            }
            _ => {}
        }
        // show_modifytable_info: MERGE's rows by action.
        if let Plan::ModifyTable {
            merge: Some(_),
            child,
            ..
        } = p
            && self.opts.analyze
            && let Some(st) = &self.stats
            && let Some(i) = st.get(p)
        {
            let total = st.get(child).map_or(0.0, |c| c.ntuples);
            let [ins, upd, del] = i.merged;
            let skipped = total - ins - upd - del;
            if self.out.format == Format::Text {
                if total > 0.0 {
                    let mut s = String::from("Tuples:");
                    for (label, v) in [
                        ("inserted", ins),
                        ("updated", upd),
                        ("deleted", del),
                        ("skipped", skipped),
                    ] {
                        if v > 0.0 {
                            s.push_str(&format!(" {label}={v:.0}"));
                        }
                    }
                    self.out.indent_text();
                    self.out.buf.push_str(&s);
                    self.out.buf.push('\n');
                }
            } else {
                self.out.float("Tuples Inserted", None, ins, 0);
                self.out.float("Tuples Updated", None, upd, 0);
                self.out.float("Tuples Deleted", None, del, 0);
                self.out.float("Tuples Skipped", None, skipped, 0);
            }
        }
    }

    /// `get_window_frame_options`.
    fn frame_options(&self, w: &WindowClause, p: &'a Plan, lvl: usize, prefix: bool) -> String {
        let o = w.frame_options;
        if o & 0x1 == 0 {
            return String::new();
        }
        let mut b = String::new();
        b.push_str(if o & 0x2 != 0 {
            "RANGE "
        } else if o & 0x4 != 0 {
            "ROWS "
        } else {
            "GROUPS "
        });
        if o & 0x10 != 0 {
            b.push_str("BETWEEN ");
        }
        let offset = |e: &Option<Expr>| {
            e.as_ref()
                .map_or(String::new(), |e| self.deparse(e, p, lvl, prefix, false))
        };
        if o & 0x20 != 0 {
            b.push_str("UNBOUNDED PRECEDING ");
        } else if o & 0x200 != 0 {
            b.push_str("CURRENT ROW ");
        } else if o & (0x800 | 0x2000) != 0 {
            b.push_str(&offset(&w.start_offset));
            b.push_str(if o & 0x800 != 0 {
                " PRECEDING "
            } else {
                " FOLLOWING "
            });
        }
        if o & 0x10 != 0 {
            b.push_str("AND ");
            if o & 0x100 != 0 {
                b.push_str("UNBOUNDED FOLLOWING ");
            } else if o & 0x400 != 0 {
                b.push_str("CURRENT ROW ");
            } else if o & (0x1000 | 0x4000) != 0 {
                b.push_str(&offset(&w.end_offset));
                b.push_str(if o & 0x1000 != 0 {
                    " PRECEDING "
                } else {
                    " FOLLOWING "
                });
            }
        }
        if o & 0x8000 != 0 {
            b.push_str("EXCLUDE CURRENT ROW ");
        } else if o & 0x10000 != 0 {
            b.push_str("EXCLUDE GROUP ");
        } else if o & 0x20000 != 0 {
            b.push_str("EXCLUDE TIES ");
        }
        b.pop();
        b
    }
}

impl<'a> Estimator<'a> {
    /// Every expression the shown node evaluates (tlist first).
    fn node_exprs(&self, sh: &Shown<'a>) -> Vec<At<'a>> {
        let (p, lvl) = (sh.p, sh.lvl);
        let mut v: Vec<At<'a>> = Vec::new();
        if let Some((tl, ctx, l)) = sh.proj {
            v.extend(tl.iter().map(|e| (e, ctx, l)));
        }
        let own = |es: &'a [Expr], v: &mut Vec<At<'a>>| v.extend(es.iter().map(|e| (e, p, lvl)));
        match p {
            Plan::Result { tlist, qual, .. } => {
                own(tlist, &mut v);
                own(qual, &mut v);
            }
            Plan::SeqScan { qual, .. }
            | Plan::SubqueryScan { qual, .. }
            | Plan::CteScan { qual, .. }
            | Plan::WorkTableScan { qual, .. } => own(qual, &mut v),
            Plan::IndexScan { qual, index, .. } => {
                v.extend(index.quals.iter().map(|(_, e)| (e, p, lvl)));
                v.extend(index.orderbys.iter().map(|(_, e)| (e, p, lvl)));
                own(qual, &mut v);
            }
            Plan::BitmapIndexScan { index, .. } => {
                v.extend(index.quals.iter().map(|(_, e)| (e, p, lvl)));
            }
            Plan::BitmapHeapScan { qual, recheck, .. } => {
                own(recheck, &mut v);
                own(qual, &mut v);
            }
            Plan::TidScan { qual, tidcond, .. } => {
                v.push((tidcond, p, lvl));
                own(qual, &mut v);
            }
            Plan::ValuesScan { lists, qual, .. } => {
                for l in lists {
                    own(l, &mut v);
                }
                own(qual, &mut v);
            }
            Plan::FunctionScan {
                functions, qual, ..
            } => {
                v.extend(functions.iter().map(|f| (&f.funcexpr, p, lvl)));
                own(qual, &mut v);
            }
            Plan::TableFuncScan { tf, qual, .. } => {
                v.extend(tf.exprs().map(|e| (e, p, lvl)));
                own(qual, &mut v);
            }
            Plan::ProjectSet { srfs, qual, .. } => {
                own(srfs, &mut v);
                own(qual, &mut v);
            }
            Plan::NestLoop {
                joinqual,
                qual,
                params,
                outer,
                ..
            } => {
                v.extend(params.iter().map(|(_, e)| (e, &**outer, lvl)));
                own(joinqual, &mut v);
                own(qual, &mut v);
            }
            Plan::HashJoin {
                hashclauses: conds,
                joinqual,
                qual,
                ..
            }
            | Plan::MergeJoin {
                mergeclauses: conds,
                joinqual,
                qual,
                ..
            } => {
                own(conds, &mut v);
                own(joinqual, &mut v);
                own(qual, &mut v);
            }
            Plan::Limit { offset, count, .. } => {
                v.extend(offset.iter().chain(count).map(|e| (e, p, lvl)));
            }
            // the aggregates' arguments (over the input): stock's Agg
            // target list holds the Aggrefs
            Plan::Agg {
                aggs,
                grouping,
                child,
                ..
            } => {
                for a in aggs {
                    let args = a.args.iter().map(|t| &t.expr);
                    v.extend(
                        (a.aggdirectargs.iter().chain(args).chain(&a.aggfilter))
                            .map(|e| (e, &**child, lvl)),
                    );
                }
                // and the InitPlans of the GROUPING() arguments as written
                // (attached to the level; its other subplans never run)
                fn inits<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
                    match e {
                        Expr::SubPlan(sp) if is_init_plan(sp) => out.push(e),
                        _ => e.children().for_each(|c| inits(c, out)),
                    }
                }
                let mut found = Vec::new();
                for e in grouping.iter().flatten().filter_map(|(_, e)| e.as_ref()) {
                    inits(e, &mut found);
                }
                v.extend(found.into_iter().map(|e| (e, &**child, lvl)));
            }
            Plan::WindowAgg {
                funcs,
                child,
                run_condition,
                qual,
                ..
            } => {
                // the window functions' arguments (over the input)
                for f in funcs {
                    v.extend(
                        f.args
                            .iter()
                            .chain(&f.aggfilter)
                            .map(|e| (e, &**child, lvl)),
                    );
                }
                own(run_condition, &mut v);
                own(qual, &mut v);
            }
            Plan::ModifyTable {
                returning,
                wcos,
                on_conflict,
                merge,
                ..
            } => {
                v.extend(
                    wcos.iter()
                        .filter_map(|w| w.qual.as_ref())
                        .map(|e| (e, p, lvl)),
                );
                // mergeActionLists / mergeJoinConditions
                for m in merge.iter() {
                    for a in &m.actions {
                        v.extend(a.qual.iter().map(|e| (e, p, lvl)));
                        v.extend(a.target_list.iter().map(|t| (&t.expr, p, lvl)));
                    }
                    v.extend(m.join_condition.iter().map(|e| (e, p, lvl)));
                }
                own(returning, &mut v);
                // onConflictSet / onConflictWhere
                if let Some(oc) = on_conflict {
                    v.extend(oc.set.iter().map(|(_, e)| (e, p, lvl)));
                    v.extend(oc.where_clause.iter().map(|e| (e, p, lvl)));
                }
            }
            _ => {}
        }
        v.extend(sh.quals.iter().copied());
        v
    }

    /// The children EXPLAIN shows under the node, with relationship.
    fn children(&self, sh: &Shown<'a>) -> Vec<(&'a Plan, usize, &'static str)> {
        let (p, lvl) = (sh.p, sh.lvl);
        match p {
            Plan::NestLoop { outer, inner, .. }
            | Plan::HashJoin { outer, inner, .. }
            | Plan::MergeJoin { outer, inner, .. } => {
                vec![(outer, lvl, "Outer"), (inner, lvl, "Inner")]
            }
            Plan::SetOp { left, right, .. } => vec![(left, lvl, "Outer"), (right, lvl, "Inner")],
            Plan::RecursiveUnion { nonrec, rec, .. } => {
                vec![(nonrec, lvl, "Outer"), (rec, lvl, "Inner")]
            }
            Plan::Append { children, .. } => {
                let keep = self.pruned.get(&(p as *const Plan));
                (children.iter().enumerate())
                    .filter(|(i, _)| keep.is_none_or(|k| k[*i]))
                    .map(|(_, c)| (c, lvl, "Member"))
                    .collect()
            }
            Plan::BitmapAnd { children, .. } | Plan::BitmapOr { children, .. } => {
                children.iter().map(|c| (c, lvl, "Member")).collect()
            }
            Plan::SubqueryScan { child, level, .. } => {
                vec![(child, level.unwrap_or(lvl), "Subquery")]
            }
            _ => same_level_children(p).map(|c| (c, lvl, "Outer")).collect(),
        }
    }

    /// The ids of the SubPlans the nodes from `p` down use (`keys`: their
    /// index scan keys' too, [`scan_key_subplans`]).
    fn subtree_subplans(&self, p: &'a Plan, lvl: usize, keys: bool, out: &mut HashSet<usize>) {
        let sh = shown(p, lvl);
        let mut sps = Vec::new();
        for e in self.node_exprs(&sh) {
            subplans(e.0, &mut sps);
            if keys {
                scan_key_subplans(e.0, &mut sps);
            }
        }
        out.extend(sps.iter().map(|s| s.plan_id));
        for (c, l, _) in self.children(&sh) {
            self.subtree_subplans(c, l, keys, out);
        }
    }

    /// Every SubPlan (and InitPlan) the plan below `p` runs, nested ones
    /// too, by plan id (a PlannedStmt's `subplans`).
    pub(crate) fn all_subplans(&self, p: &'a Plan, lvl: usize) -> Vec<&'a SubPlan> {
        fn walk<'a>(est: &Estimator<'a>, p: &'a Plan, lvl: usize, out: &mut Vec<&'a SubPlan>) {
            let sh = shown(p, lvl);
            let mut sps = Vec::new();
            for e in est.node_exprs(&sh) {
                subplans(e.0, &mut sps);
            }
            for sp in sps {
                if !out.iter().any(|o| o.plan_id == sp.plan_id) {
                    out.push(sp);
                    walk(est, &sp.plan, sp.level, out);
                }
            }
            for (c, l, _) in est.children(&sh) {
                walk(est, c, l, out);
            }
        }
        let mut out = Vec::new();
        walk(self, p, lvl, &mut out);
        out.sort_by_key(|s| s.plan_id);
        out
    }

    /// The InitPlans of the level whose top node is `p`, in creation order.
    fn init_plans(&self, p: &'a Plan, lvl: usize, out: &mut Vec<&'a SubPlan>) {
        let sh = shown(p, lvl);
        if sh.lvl != lvl {
            return;
        }
        let mut sps = Vec::new();
        for e in self.node_exprs(&sh) {
            subplans(e.0, &mut sps);
        }
        out.extend(sps.into_iter().filter(|s| is_init_plan(s)));
        for (c, l, _) in self.children(&sh) {
            if l == lvl {
                self.init_plans(c, lvl, out);
            }
        }
    }

    /// The subplan's cost as an expression (`cost_subplan`).
    pub(crate) fn subplan_cost(&self, sp: &'a SubPlan) -> QualCost {
        if sp.out_col > 0 {
            // a column of a MULTIEXPR subplan: costed by the entry itself
            return QualCost::default();
        }
        let e = self.est(&sp.plan, sp.level);
        let mut c = self
            .cp
            .qual_cost(self.cat, sp.testexpr.iter(), &|s| self.subplan_cost(s));
        let run = e.total - e.startup;
        if is_init_plan(sp) {
            // charged to the level's root (SS_charge_for_initplans)
            return c;
        }
        if sp.use_hash_table {
            // a one-time cost: the subquery and loading the hash table
            c.startup += e.total + self.cp.cpu_operator_cost * e.rows;
            return c;
        }
        match sp.sub_link_type {
            SubLinkType::Exists => c.per_tuple += run / clamp_row_est(e.rows),
            SubLinkType::Any | SubLinkType::All => {
                c.per_tuple += 0.5 * run + 0.5 * e.rows * self.cp.cpu_operator_cost
            }
            _ => c.per_tuple += run,
        }
        // an uncorrelated subplan that materializes pays its startup once
        if sp.par_params.is_empty() && crate::plan::materializes_output(&sp.plan) {
            c.startup += e.startup;
        } else {
            c.per_tuple += e.startup;
        }
        c
    }

    pub(crate) fn qual_cost(&self, es: impl IntoIterator<Item = &'a Expr>) -> QualCost {
        self.cp.qual_cost(self.cat, es, &|s| self.subplan_cost(s))
    }

    /// approx_tuple_count's product of each clause's selectivity.
    pub(crate) fn clause_sels(&self, clauses: &[&Expr], lvl: usize) -> f64 {
        clauses
            .iter()
            .map(|c| self.selectivity(&[c], lvl))
            .product()
    }

    pub(crate) fn selectivity(&self, quals: &[&Expr], lvl: usize) -> f64 {
        let ors = match lvl {
            usize::MAX => self.or_sels_cur,
            _ => self.or_sels.get(lvl).copied(),
        };
        let or_of = |q: &Expr| ors.and_then(|o| o.iter().find(|o| o.0 == *q));
        if !quals.iter().any(|q| or_of(q).is_some()) {
            return self.selectivity_raw(quals, lvl);
        }
        // a join OR clause that gave tables restrictions: its cached
        // norm_selec (clause_selectivity), divided by each one's
        let (ors, rest): (Vec<&Expr>, Vec<&Expr>) = quals.iter().partition(|q| or_of(q).is_some());
        let mut s = if rest.is_empty() {
            1.0
        } else {
            self.selectivity_raw(&rest, lvl)
        };
        for q in ors {
            let n = (or_of(q).into_iter().flat_map(|o| &o.1))
                .fold(self.selectivity_raw(&[q], lvl), |n, d| (n / d).min(1.0));
            s *= n;
        }
        s
    }

    fn selectivity_raw(&self, quals: &[&Expr], lvl: usize) -> f64 {
        let owned: Vec<Expr>;
        let quals = match self.phv_params.is_empty() {
            true => quals,
            false => {
                owned = (quals.iter())
                    .map(|&q| {
                        let mut q = q.clone();
                        crate::plan::phv_params_as_vars(&mut q, &self.phv_params);
                        q
                    })
                    .collect();
                &owned.iter().collect::<Vec<_>>()
            }
        };
        let rels = self.rels.borrow();
        let col = |v: &Var| {
            self.col_stat(&rels, lvl, v).map(|st| cost::ColStat {
                // only ctid's estimate uses the page count
                pages: if v.varattno == -1 {
                    let cur = (self.cat.locator(self.cluster, st.relid))
                        .and_then(|l| self.cluster.nblocks(l))
                        .unwrap_or(0);
                    cost::rel_size(self.cat, st.relid, cur).0
                } else {
                    0.0
                },
                ..st
            })
        };
        let table = |varno: usize| {
            let r = rels.get(&(lvl, varno))?;
            // ponytail: no index expressions or extended statistics for
            // an appendrel parent's own clauses
            (r.2 != 0 && !self.inh_rels.borrow().contains(&(lvl, varno)))
                .then(|| (r.2, r.0, self.expr_stats_denied.contains(&r.2)))
        };
        cost::selectivity_with_index_exprs(self.cat, quals, &table, &col)
    }

    /// A costed subquery or CTE scan: a relation of `tuples` rows whose
    /// `n` columns are `child`'s (at level `l`). Only a subquery's columns
    /// take their Vars' widths (`set_subquery_size_estimates`; a CTE's are
    /// its types').
    #[allow(clippy::too_many_arguments)]
    fn subquery_rel(
        &self,
        lvl: usize,
        rti: usize,
        child: &Plan,
        l: usize,
        n: usize,
        tuples: f64,
        cte: bool,
    ) {
        // set operation inputs all scan as SETOP_VARNO, so they can't be
        // told apart here ([`Self::setop_groups`] looks into each input)
        if rti == SETOP_VARNO {
            return;
        }
        self.rels
            .borrow_mut()
            .insert((lvl, rti), (tuples, tuples, 0));
        let cols = (0..n)
            .map(|i| {
                let c = subquery_col(child, i, l, self.group_keys.get(l).copied());
                let width = (c.width_var.filter(|_| !cte)).and_then(|v| self.var_width(&v, l));
                (c.var, width)
            })
            .collect();
        self.subqs.borrow_mut().insert((lvl, rti), (l, cols));
    }

    /// `examine_variable` of column `v` of a costed scan at `lvl`: a
    /// table's statistics (`unique`: `has_unique_index`); a subquery's or
    /// CTE's column (`examine_simple_variable`'s RTE_SUBQUERY and RTE_CTE
    /// cases) has those of the column it is in the subquery, if it is a
    /// plain one, and its scan's tuple count.
    pub(crate) fn col_stat(
        &self,
        rels: &HashMap<(usize, usize), RelStat>,
        lvl: usize,
        v: &Var,
    ) -> Option<cost::ColStat<'a>> {
        if let Some(pv) = self
            .phv_vars
            .get(&(v.varno, v.varattno))
            .filter(|_| lvl == usize::MAX)
        {
            return self.col_stat(rels, lvl, pv);
        }
        let r = rels.get(&(lvl, v.varno))?;
        if self.inh_rels.borrow().contains(&(lvl, v.varno)) {
            let st = cost::ColStat::of(self.cat, r.2, v.varattno, r.0, false);
            return Some(st.inherited(self.cat));
        }
        if r.2 != 0 {
            let unique = cost::has_unique_index(self.cat, r.2, v.varattno);
            return Some(cost::ColStat {
                cluster: Some(self.cluster),
                ..cost::ColStat::of(self.cat, r.2, v.varattno, r.0, unique)
            });
        }
        let mut st = cost::ColStat {
            tuples: r.0,
            // (a boolean column: two values, as without statistics)
            unique: v.vartype != types::typoid::BOOL
                && self.values_rels.borrow().contains(&(lvl, v.varno)),
            ..Default::default()
        };
        self.simple_var(rels, lvl, v, &mut st);
        Some(st)
    }

    /// `examine_simple_variable`: the statistics `v` (at `lvl`) has, into
    /// `st`.
    fn simple_var(
        &self,
        rels: &HashMap<(usize, usize), RelStat>,
        lvl: usize,
        v: &Var,
        st: &mut cost::ColStat,
    ) {
        match rels.get(&(lvl, v.varno)) {
            Some(r) if r.2 != 0 => {
                st.relid = r.2;
                st.attno = v.varattno;
                st.inh = self.inh_rels.borrow().contains(&(lvl, v.varno));
                st.stats = crate::plan::selfuncs::col_stats(self.cat, r.2, v.varattno, st.inh);
            }
            Some(_) if v.varattno > 0 => {
                let subqs = self.subqs.borrow();
                let Some((l, cols)) = subqs.get(&(lvl, v.varno)) else {
                    return;
                };
                match cols.get(v.varattno as usize - 1) {
                    Some((Ok(sv), _)) => self.simple_var(rels, *l, sv, st),
                    Some((Err(unique), _)) => st.unique |= unique,
                    None => {}
                }
            }
            _ => {}
        }
    }

    /// The width of a table scan returning `cols`.
    /// Only the columns in the rel's reltarget count (`set_rel_width`):
    /// those used above the scan, not just in its own filter.
    pub(crate) fn cols_width(
        &self,
        lvl: usize,
        rti: usize,
        relid: storage::Oid,
        cols: &[i16],
    ) -> i32 {
        let attrs = self.cat.columns(relid);
        let rt = match lvl {
            usize::MAX => self.reltarget_cur,
            _ => self.reltargets.get(lvl).copied(),
        }
        .and_then(|m| m.get(&rti));
        cols.iter()
            .filter(|a| rt.is_none_or(|s| s.contains(a)))
            .map(|&a| match a {
                a if a > 0 => attrs.get(a as usize - 1).map_or(0, |at| {
                    cost::attavgwidth(self.cat, relid, a, at.atttypid, at.atttypmod)
                }),
                -1 => 6,
                // set_rel_width: a whole row is the columns' widths and
                // the tuple header (get_relation_data_width)
                0 => (attrs.iter())
                    .filter(|a| a.attnum > 0 && !a.attisdropped)
                    .map(|a| cost::attavgwidth(self.cat, relid, a.attnum, a.atttypid, a.atttypmod))
                    .fold(24i32, i32::saturating_add),
                _ => 4,
            })
            .sum()
    }

    /// The table of costed scan `rti` (none: not a table's).
    pub(crate) fn rel_relid(&self, lvl: usize, rti: usize) -> Option<storage::Oid> {
        (self.rels.borrow().get(&(lvl, rti)))
            .map(|r| r.2)
            .filter(|&o| o != 0)
    }

    /// `set_pathtarget_cost_width`: a column of a costed table scan by
    /// its `attr_widths` (pg_statistic's width if analyzed).
    fn width(&self, es: &[Expr], lvl: usize) -> i32 {
        es.iter()
            .map(|e| match e {
                Expr::Var(v) => self.var_width(v, lvl),
                _ => None,
            })
            .zip(es)
            .map(|(w, e)| w.unwrap_or_else(|| cost::expr_width(self.cat, e)))
            .sum()
    }

    /// The `attr_widths` entry of Var `v` of a costed scan, if it has one:
    /// a table column's, or a subquery column's that is a plain Var
    /// (`set_subquery_size_estimates`).
    fn var_width(&self, v: &Var, lvl: usize) -> Option<i32> {
        if v.varattno <= 0 || v.varlevelsup != 0 {
            return None;
        }
        let r = *self.rels.borrow().get(&(lvl, v.varno))?;
        if r.2 != 0 {
            return Some(cost::attavgwidth(
                self.cat,
                r.2,
                v.varattno,
                v.vartype,
                v.vartypmod,
            ));
        }
        let subqs = self.subqs.borrow();
        subqs
            .get(&(lvl, v.varno))?
            .1
            .get(v.varattno as usize - 1)?
            .1
    }

    /// `set_append_rel_size`: an inheritance parent's relation `rti` (its
    /// columns' statistics its tree's): its members' tuples and rows.
    fn append_rel(&self, children: &'a [Plan], lvl: usize, rti: usize, relid: storage::Oid) {
        fn size(ex: &Estimator, p: &Plan, lvl: usize) -> Option<(f64, f64)> {
            let sh = shown(p, lvl);
            match sh.p {
                Plan::SeqScan { scanrelid, .. }
                | Plan::TidScan { scanrelid, .. }
                | Plan::IndexScan { scanrelid, .. }
                | Plan::BitmapHeapScan { scanrelid, .. } => {
                    let r = *ex.rels.borrow().get(&(sh.lvl, *scanrelid))?;
                    Some((r.0, r.1))
                }
                Plan::Sort { child, .. }
                | Plan::Material { child, .. }
                | Plan::Gather { child, .. } => size(ex, child, lvl),
                Plan::Append { children, .. } => (children.iter())
                    .map(|c| size(ex, c, lvl))
                    .try_fold((0.0, 0.0), |a, s| s.map(|s| (a.0 + s.0, a.1 + s.1))),
                _ => None,
            }
        }
        let mut tuples = 0.0;
        let mut rows = 0.0;
        for c in children {
            let Some((t, r)) = size(self, c, lvl) else {
                return;
            };
            tuples += t;
            rows += r;
        }
        self.rels
            .borrow_mut()
            .insert((lvl, rti), (tuples, rows, relid));
        self.inh_rels.borrow_mut().insert((lvl, rti));
    }

    /// A partitionwise join's Append of child joins: the parents of the
    /// partitions they scan, sized like [`Self::append_rel`] (the join's
    /// parent appendrels, `set_append_rel_size`), unless known already.
    // ponytail: a partition's own parent only (multi-level: not the top's)
    fn pw_join_rels(&self, children: &'a [Plan], lvl: usize) {
        fn scans(p: &Plan, out: &mut Vec<usize>) {
            match p {
                Plan::SeqScan { scanrelid, .. }
                | Plan::TidScan { scanrelid, .. }
                | Plan::IndexScan { scanrelid, .. }
                | Plan::BitmapHeapScan { scanrelid, .. } => out.push(*scanrelid),
                _ => same_level_children(p).for_each(|c| scans(c, out)),
            }
        }
        let Some(members) = self.members_at(lvl) else {
            return;
        };
        let mut rtis = Vec::new();
        children.iter().for_each(|c| scans(c, &mut rtis));
        let mut parents: HashMap<usize, RelStat> = HashMap::default();
        {
            let rels = self.rels.borrow();
            for r in rtis {
                let (Some(&(p, relid, _)), Some(s)) = (members.get(&r), rels.get(&(lvl, r))) else {
                    continue;
                };
                let e = parents.entry(p).or_insert((0.0, 0.0, relid));
                (e.0, e.1) = (e.0 + s.0, e.1 + s.1);
            }
        }
        let mut rels = self.rels.borrow_mut();
        for (p, s) in parents {
            if let std::collections::hash_map::Entry::Vacant(e) = rels.entry((lvl, p)) {
                e.insert(s);
                self.inh_rels.borrow_mut().insert((lvl, p));
            }
        }
    }

    /// `mark_dummy_rel` of base relation `rti`: its rows are 0 for later
    /// estimates (`estimate_num_groups` clamps its distinct values).
    pub(crate) fn mark_dummy(&self, lvl: usize, rti: usize) {
        if let Some(r) = self.rels.borrow_mut().get_mut(&(lvl, rti)) {
            r.1 = 0.0;
        }
    }

    /// The rows of `p`'s relation: a partial plan's estimate is per
    /// worker (costsize.c divides by `get_parallel_divisor`).
    pub(crate) fn rel_rows(&self, p: &'a Plan, lvl: usize) -> f64 {
        let e = self.est(p, lvl);
        if partial_workers(p) == 0 {
            return e.rows;
        }
        // (a set operation leaf's scan: its subquery's level)
        let s = shown(p, lvl);
        match s.p {
            Plan::SeqScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. } => {
                (self.rels.borrow().get(&(s.lvl, *scanrelid))).map_or(e.rows, |r| r.1)
            }
            Plan::Hash { child, .. }
            | Plan::Sort { child, .. }
            | Plan::Material { child, .. }
            | Plan::Memoize { child, .. } => self.rel_rows(child, lvl),
            // an appendrel's rows: its members'
            Plan::Append { children, .. } => children.iter().map(|c| self.rel_rows(c, lvl)).sum(),
            _ => (self.rel_rows.borrow().get(&(p as *const Plan)).copied()).unwrap_or(e.rows),
        }
    }

    /// A partial join's estimate from its relation's `rows`.
    fn partial_join_rows(&self, raw: &Plan, outer: &Plan, rows: f64) -> f64 {
        let w = partial_workers(outer);
        if w == 0 {
            return rows;
        }
        self.rel_rows.borrow_mut().insert(raw as *const Plan, rows);
        clamp_row_est(rows / self.cp.parallel_divisor(w))
    }

    /// The estimates of `raw` as shown (memoized).
    pub(crate) fn est(&self, raw: &'a Plan, lvl: usize) -> Est {
        if let Some(e) = self.memo.borrow().get(&(raw as *const Plan)) {
            return *e;
        }
        let e = self.est_bounded(raw, lvl, None);
        self.memo.borrow_mut().insert(raw as *const Plan, e);
        e
    }

    fn est_bounded(&self, raw: &'a Plan, lvl: usize, bound: Option<f64>) -> Est {
        let lvl0 = lvl;
        let sh = shown(raw, lvl);
        let (p, lvl) = (sh.p, sh.lvl);
        let cp = self.cp;
        let merged: Vec<&Expr> = sh.quals.iter().map(|q| q.0).collect();
        for &(f, l) in &sh.folded {
            if let Plan::SubqueryScan {
                scanrelid,
                ncols,
                child,
                level: Some(sub),
                ..
            } = f
            {
                let rows = self.est(child, *sub).rows;
                self.subquery_rel(l, *scanrelid, child, *sub, *ncols, rows, false);
            }
        }
        let scan = |own: &'a [Expr], tuples: f64, extra_per: f64, startup0: f64| -> Est {
            let quals: Vec<&Expr> = own.iter().chain(merged.iter().copied()).collect();
            let qc = self.qual_cost(quals.iter().copied());
            let rows = clamp_row_est(tuples * self.selectivity(&quals, lvl));
            let startup = startup0 + qc.startup;
            Est {
                startup,
                total: startup + (cp.cpu_tuple_cost + qc.per_tuple + extra_per) * tuples,
                rows,
                width: 0,
            }
        };
        let mut e = match p {
            Plan::Dummy { .. } => Est {
                startup: 0.0,
                total: 0.0,
                rows: 0.0,
                width: 0,
            },
            Plan::ForeignRel {
                layout,
                tlist,
                cost,
                ..
            } if !tlist.is_empty() => Est {
                startup: cost.0,
                total: cost.1,
                rows: cost.2,
                width: self.width(tlist, lvl),
            },
            Plan::ForeignRel { layout, cost, .. } => Est {
                startup: cost.0,
                total: cost.1,
                rows: cost.2,
                width: (layout.iter())
                    .map(|&(r, a)| {
                        let relid = self.rels.borrow().get(&(lvl, r)).map_or(0, |x| x.2);
                        self.cols_width(lvl, r, relid, &[a])
                    })
                    .sum(),
            },
            Plan::SeqScan {
                scanrelid,
                relid,
                cols,
                qual,
                fdw: Some(f),
                ..
            } => {
                // set_foreign_size, set_foreign_pathlist: the wrapper's
                // estimates (its first path)
                let width = self.cols_width(lvl, *scanrelid, *relid, cols);

                let rel = crate::fdw::ForeignRel {
                    cat: self.cat,
                    relid: *relid,
                    rti: *scanrelid,
                    cols,
                    width,
                    lock: f.lock,
                    user: f.user,
                };
                let routine = crate::fdw::routine_by_relid(self.cat, *relid).ok();
                let quals: Vec<&Expr> = (qual.iter().chain(&f.remote))
                    .chain(merged.iter().copied())
                    .collect();
                let pcx = self.fdw.as_deref();
                let size = routine.map_or(crate::fdw::RelSize::default(), |r| {
                    r.get_rel_size(&rel, &quals, pcx)
                });
                // (a parameterized scan's: the relation's own rows stay its
                // plain scan's)
                let keep = f.cost.is_some() && self.rels.borrow().contains_key(&(lvl, *scanrelid));
                let insert = |rows| {
                    if !keep {
                        (self.rels.borrow_mut())
                            .insert((lvl, *scanrelid), (size.tuples, rows, *relid));
                    }
                };
                insert(size.tuples);
                let qc = self.qual_cost(quals.iter().copied());
                let rows = clamp_row_est(size.tuples * self.selectivity(&quals, lvl));
                let planner = crate::fdw::api::HostPlanner::of(self, lvl);
                let path =
                    routine.and_then(|r| r.scan_path(&rel, &quals, &size, qc, rows, f, &planner));
                // (use_remote_estimate: the remote server's rows and width)
                let (rows, width) = path.as_ref().and_then(|p| p.rows).unwrap_or((rows, width));
                insert(rows);
                // (one doing the ORDER BY or LIMIT too)
                if let Some((startup, total, rows)) = f.cost {
                    return Est {
                        startup,
                        total,
                        rows,
                        width,
                    };
                }
                Est {
                    startup: path.as_ref().map_or(0.0, |p| p.startup),
                    total: path.as_ref().map_or(0.0, |p| p.total),
                    rows,
                    width,
                }
            }
            Plan::SeqScan {
                scanrelid,
                relid,
                cols,
                qual_only: _,
                qual,
                sample,
                fdw: None,
                parallel,
            } => {
                let cur = self
                    .cat
                    .locator(self.cluster, *relid)
                    .and_then(|l| self.cluster.nblocks(l))
                    .unwrap_or(0);
                let (mut pages, mut tuples) = cost::rel_size(self.cat, *relid, cur);
                let (seq_cost, rnd_cost) = self.page_costs(*relid);
                let mut page_cost = seq_cost;
                // set_tablesample_rel_size (SampleScanGetSampleSize of
                // bernoulli.c / system.c) and cost_samplescan: system reads
                // a sample of the pages, at random
                if let Some(ts) = sample {
                    let f = ts.fract.unwrap_or(0.1) as f64;
                    if ts.tsmhandler == crate::exec::sample::SYSTEM {
                        pages = clamp_row_est(pages * f).floor();
                        page_cost = rnd_cost;
                    }
                    tuples = clamp_row_est(tuples * f);
                }
                self.rels
                    .borrow_mut()
                    .insert((lvl, *scanrelid), (tuples, tuples, *relid));
                let mut e = scan(qual, tuples, 0.0, 0.0);
                let rel_rows = e.rows;
                if *parallel > 0 {
                    // cost_seqscan: the CPU cost and rows are per worker
                    let div = cp.parallel_divisor(*parallel);
                    e.total = e.startup + (e.total - e.startup) / div;
                    e.rows = clamp_row_est(e.rows / div);
                }
                e.total += page_cost * pages;
                self.rels
                    .borrow_mut()
                    .insert((lvl, *scanrelid), (tuples, rel_rows, *relid));
                e.width = self.cols_width(lvl, *scanrelid, *relid, cols);
                e
            }
            Plan::IndexScan {
                scanrelid,
                relid,
                cols,
                cost: c,
                ..
            }
            | Plan::BitmapHeapScan {
                scanrelid,
                relid,
                cols,
                cost: c,
                ..
            }
            | Plan::TidScan {
                scanrelid,
                relid,
                cols,
                cost: c,
                ..
            } => {
                let rows = if c.rel_rows > 0.0 { c.rel_rows } else { c.rows };
                self.rels
                    .borrow_mut()
                    .insert((lvl, *scanrelid), (c.tuples, rows, *relid));
                Est {
                    startup: c.startup,
                    total: c.total,
                    rows: c.rows,
                    width: self.cols_width(lvl, *scanrelid, *relid, cols),
                }
            }
            Plan::BitmapIndexScan { cost: c, .. }
            | Plan::BitmapAnd { cost: c, .. }
            | Plan::BitmapOr { cost: c, .. } => Est {
                startup: c.startup,
                total: c.total,
                rows: c.rows,
                width: 0,
            },
            Plan::ValuesScan {
                lists,
                qual,
                scanrelid,
                ..
            } => {
                let tuples = lists.len() as f64;
                let mut e = scan(qual, tuples, cp.cpu_operator_cost, 0.0);
                e.width = lists.first().map_or(0, |l| self.width(l, lvl));
                // (set_values_size_estimates: rel->tuples)
                (self.rels.borrow_mut()).insert((lvl, *scanrelid), (tuples, e.rows, 0));
                self.values_rels.borrow_mut().insert((lvl, *scanrelid));
                e
            }
            Plan::FunctionScan {
                functions,
                qual,
                child,
                ..
            } => {
                let fc = self.qual_cost(functions.iter().map(|f| &f.funcexpr));
                let tuples = functions
                    .iter()
                    .map(|f| self.function_rows(&f.funcexpr))
                    .fold(1.0, f64::max);
                let mut e = scan(qual, tuples, 0.0, fc.startup + fc.per_tuple);
                if let Plan::FunctionScan { scanrelid, .. } = p {
                    // relid 0: no statistics, but estimate_num_groups sees its size
                    self.rels
                        .borrow_mut()
                        .insert((lvl, *scanrelid), (tuples, e.rows, 0));
                }
                e.width = functions
                    .iter()
                    .map(|f| cost::expr_width(self.cat, &f.funcexpr))
                    .sum();
                if let Some(c) = child {
                    // ponytail: a LATERAL function scan costed as a nested loop.
                    let o = self.est(c, lvl);
                    e = cp.nestloop(
                        o,
                        e,
                        cp.rescan(p, e),
                        clamp_row_est(o.rows * e.rows),
                        QualCost::default(),
                    );
                }
                e
            }
            Plan::TableFuncScan {
                tf, qual, child, ..
            } => {
                let fc = self.qual_cost(tf.exprs());
                let mut e = scan(qual, 100.0, 0.0, fc.startup + fc.per_tuple);
                e.width = tf
                    .coltypes
                    .iter()
                    .zip(&tf.coltypmods)
                    .map(|(t, m)| cost::typavgwidth(self.cat, *t, *m))
                    .sum();
                if let Some(c) = child {
                    // ponytail: a LATERAL table function scan costed as a nested loop.
                    let o = self.est(c, lvl);
                    e = cp.nestloop(
                        o,
                        e,
                        cp.rescan(p, e),
                        clamp_row_est(o.rows * e.rows),
                        QualCost::default(),
                    );
                }
                e
            }
            Plan::SubqueryScan {
                scanrelid,
                ncols,
                qual,
                child,
                level,
                ..
            } => {
                let c = self.est(child, level.unwrap_or(lvl));
                if let Some(l) = level {
                    self.subquery_rel(lvl, *scanrelid, child, *l, *ncols, c.rows, false);
                }
                let mut e = scan(qual, c.rows, 0.0, c.startup);
                e.total += c.total - c.startup;
                e.width = c.width;
                e
            }
            Plan::CteScan {
                scanrelid,
                cte,
                qual,
                ncols,
            } => {
                let Some((plan, l)) = self.ctes.get(*cte).copied().flatten() else {
                    return Est::default();
                };
                let c = self.est(plan, l);
                self.subquery_rel(lvl, *scanrelid, plan, l, *ncols, c.rows, true);
                let mut e = scan(qual, c.rows, cp.cpu_tuple_cost, 0.0);
                e.width = c.width;
                e
            }
            Plan::WorkTableScan {
                qual,
                scanrelid,
                coltypes,
                rows,
                ..
            } => {
                let rows = *rows;
                let mut e = scan(qual, rows, cp.cpu_tuple_cost, 0.0);
                // set_rel_width: the type widths of the columns used above
                let rt = match lvl {
                    usize::MAX => self.reltarget_cur,
                    _ => self.reltargets.get(lvl).copied(),
                }
                .and_then(|m| m.get(scanrelid));
                e.width = (coltypes.iter().enumerate())
                    .filter(|(i, _)| rt.is_none_or(|s| s.contains(&(*i as i16 + 1))))
                    .map(|(_, &(t, m))| cost::typavgwidth(self.cat, t, m))
                    .sum();
                e
            }
            Plan::NestLoop {
                jointype,
                outer,
                inner,
                joinqual,
                qual,
                params,
                size: planned,
                inner_unique,
            } => {
                let o = self.est(outer, lvl);
                let i = self.est(inner, lvl);
                let mut all_jq: Vec<&Expr> = joinqual.iter().collect();
                let mut fq: Vec<&Expr> = qual.iter().collect();
                if is_inner(*jointype) {
                    all_jq.extend(merged.iter().copied());
                } else {
                    fq.extend(merged.iter().copied());
                }
                let (rhs, rhs_rows) = self.semi_rhs(*jointype, outer, inner, o, i, lvl);
                let (orows, irows) = (self.rel_rows(outer, lvl), self.rel_rows(inner, lvl));
                let rows = planned.map(|p| p.0).unwrap_or_else(|| {
                    self.join_rows(*jointype, orows, irows, &all_jq, &fq, &rhs, rhs_rows, lvl)
                });
                let rows = self.partial_join_rows(raw, outer, rows);
                let qc = self.qual_cost(all_jq.iter().chain(&fq).copied());
                let f = inner_unique.or_else(|| {
                    self.join_factors(*jointype, &all_jq, &fq, &rhs, rhs_rows, i.rows, lvl)
                });
                // has_indexed_join_quals
                let indexed = all_jq.is_empty()
                    && fq.is_empty()
                    && !params.is_empty()
                    && crate::plan::indxpath::is_simple_index_scan(inner);
                cp.nestloop_ex(o, i, self.rescan(inner, i, lvl), rows, qc, f, indexed)
            }
            Plan::HashJoin {
                jointype,
                outer,
                inner,
                hashclauses,
                joinqual,
                qual,
                size: planned,
                inner_unique,
            } => {
                let o = self.est(outer, lvl);
                let i = self.est(inner, lvl);
                let hc: Vec<&Expr> = hashclauses.iter().collect();
                let mut jq: Vec<&Expr> = hc.iter().copied().chain(joinqual).collect();
                let mut fq: Vec<&Expr> = qual.iter().collect();
                if is_inner(*jointype) {
                    jq.extend(merged.iter().copied());
                } else {
                    fq.extend(merged.iter().copied());
                }
                let (rhs, rhs_rows) = self.semi_rhs(*jointype, outer, inner, o, i, lvl);
                let (orows, irows) = (self.rel_rows(outer, lvl), self.rel_rows(inner, lvl));
                let rows = planned.map(|p| p.0).unwrap_or_else(|| {
                    self.join_rows(*jointype, orows, irows, &jq, &fq, &rhs, rhs_rows, lvl)
                });
                let rows = self.partial_join_rows(raw, outer, rows);
                let parallel = inner.parallel_aware().then(|| {
                    let iw = partial_workers(inner);
                    (i.rows * cp.parallel_divisor(iw), partial_workers(outer))
                });
                let others: Vec<&Expr> = jq[hc.len()..].iter().chain(&fq).copied().collect();
                let keys: Vec<&Expr> = hc.iter().map(|c| inner_key(c)).collect();
                let sc = cost::SemiCost {
                    factors: inner_unique.or_else(|| {
                        self.join_factors(*jointype, &jq, &fq, &rhs, rhs_rows, i.rows, lvl)
                    }),
                    anti: *jointype == JoinType::Anti,
                    unique_inner_rel: matches!(
                        jointype,
                        JoinType::UniqueInner | JoinType::UniqueInnerPartial
                    ),
                    parallel,
                };
                let sel = self.clause_sels(&hc, lvl);
                self.hashjoin_est(o, i, &hc, &others, &keys, rows, sc, sel, lvl)
                    .0
            }
            Plan::Hash { child, .. } => {
                let mut e = self.est(child, lvl);
                e.startup = e.total;
                e
            }
            Plan::Gather {
                child,
                workers,
                merge,
                single_copy,
                rows: planned,
                ..
            } => {
                let sub = self.est(child, lvl);
                if *single_copy {
                    // standard_planner's debug_parallel_query Gather
                    Est {
                        startup: sub.startup + cp.parallel_setup_cost,
                        total: sub.total
                            + cp.parallel_setup_cost
                            + cp.parallel_tuple_cost * sub.rows,
                        ..sub
                    }
                } else {
                    // a scan or join relation's partial path: the relation's
                    // rows (a partial aggregate's: compute_gather_rows)
                    let mut c: &Plan = child;
                    while let Plan::Sort { child, .. } = c {
                        c = child;
                    }
                    let rows = match c {
                        _ if planned.is_some() => *planned,
                        // (and a partial DISTINCT's)
                        Plan::Agg { .. } | Plan::Unique { .. } | Plan::Limit { .. } => None,
                        // (a Parallel Append of partial aggregates)
                        Plan::Append { children, .. }
                            if children.iter().all(|c| matches!(c, Plan::Agg { .. })) =>
                        {
                            None
                        }
                        c if !merge.is_empty() && matches!(**child, Plan::Sort { .. }) => {
                            Some(cp.sorted_gather_rows(sub.rows, *workers, self.rel_rows(c, lvl)))
                        }
                        c => Some(self.rel_rows(c, lvl)),
                    };
                    if merge.is_empty() {
                        cp.gather(sub, *workers, rows)
                    } else {
                        cp.gather_merge(sub, *workers, rows)
                    }
                }
            }
            Plan::MergeJoin {
                jointype,
                outer,
                inner,
                mergeclauses,
                strategies,
                joinqual,
                qual,
                size: planned,
                inner_unique,
            } => {
                let o = self.est(outer, lvl);
                let (i, mat) = match &**inner {
                    Plan::Material {
                        child,
                        for_merge: true,
                    } => (self.est(child, lvl), true),
                    _ => (self.est(inner, lvl), false),
                };
                let mc: Vec<&Expr> = mergeclauses.iter().collect();
                let mut jq: Vec<&Expr> = mc.iter().copied().chain(joinqual).collect();
                let mut fq: Vec<&Expr> = qual.iter().collect();
                if is_inner(*jointype) {
                    jq.extend(merged.iter().copied());
                } else {
                    fq.extend(merged.iter().copied());
                }
                let inner_plan = match &**inner {
                    Plan::Material {
                        child,
                        for_merge: true,
                    } => child,
                    p => p,
                };
                let (rhs, rhs_rows) = self.semi_rhs(*jointype, outer, inner_plan, o, i, lvl);
                let (orows, irows) = (self.rel_rows(outer, lvl), self.rel_rows(inner_plan, lvl));
                let rows = planned.map(|p| p.0).unwrap_or_else(|| {
                    self.join_rows(*jointype, orows, irows, &jq, &fq, &rhs, rhs_rows, lvl)
                });
                let rows = self.partial_join_rows(raw, outer, rows);
                let others: Vec<&Expr> = jq[mc.len()..].iter().chain(&fq).copied().collect();
                let f = inner_unique.or_else(|| {
                    self.join_factors(*jointype, &jq, &fq, &rhs, rhs_rows, i.rows, lvl)
                });
                // skip_mark_restore, or a unique-ified outer side
                let no_rescan =
                    (f.is_some() && others.is_empty()) || *jointype == JoinType::UniqueOuter;
                // (the merge clauses have the outer side first)
                let strategy = strategies.first().copied().unwrap_or_default();
                let scansel =
                    self.merge_scansel(mc.first().copied(), true, strategy, *jointype, lvl);
                let sel = self.clause_sels(&mc, lvl);
                let (bare, m, _) =
                    self.mergejoin_est(o, i, &mc, &others, rows, no_rescan, scansel, sel);
                if mat { m } else { bare }
            }
            Plan::Material {
                child,
                for_merge: true,
            } => {
                let mut e = self.est(child, lvl);
                e.total += cp.cpu_operator_cost * e.rows;
                e
            }
            Plan::Material { child, .. } => cp.material(self.est(child, lvl)),
            // create_memoize_path
            Plan::Memoize { child, .. } => {
                let e = self.est(child, lvl);
                Est {
                    startup: e.startup + cp.cpu_tuple_cost,
                    total: e.total + cp.cpu_tuple_cost,
                    ..e
                }
            }
            // create_lockrows_path
            Plan::LockRows { child, .. } => {
                let e = self.est(child, lvl);
                Est {
                    total: e.total + cp.cpu_tuple_cost * e.rows,
                    ..e
                }
            }
            Plan::Sort {
                child, presorted, ..
            } if *presorted > 0 => {
                let Plan::Sort { keys, .. } = p else {
                    unreachable!()
                };
                let input = self.est(child, lvl);
                let cols = keys[..*presorted].iter().map(|k| k.col);
                let groups = self.presorted_groups(child, lvl, cols, input.rows.max(2.0));
                cp.incremental_sort(input, Some(groups), bound)
            }
            Plan::Sort { child, .. } => cp.sort(self.est(child, lvl), bound),
            Plan::Limit {
                offset,
                count,
                child,
                ..
            } => {
                // preprocess_limit: NULL means none; a non-constant is
                // estimated (Some(None)).
                let (offset_arg, count_arg) = cost::limit_args(offset.as_ref(), count.as_ref());
                let input = match (shown(child, lvl).p, count_arg, offset_arg) {
                    (Plan::Sort { .. }, Some(Some(n)), None | Some(Some(_))) => {
                        let off = offset_arg.flatten().unwrap_or(0.0);
                        let e = self.est_bounded(child, lvl, Some(n + off));
                        self.memo.borrow_mut().insert(&**child as *const Plan, e);
                        e
                    }
                    (Plan::Append { merge, ordered, .. }, Some(Some(n)), None | Some(Some(_)))
                        if !merge.is_empty() || *ordered =>
                    {
                        let off = offset_arg.flatten().unwrap_or(0.0);
                        let e = self.est_bounded(child, lvl, Some(n + off));
                        self.memo.borrow_mut().insert(&**child as *const Plan, e);
                        e
                    }
                    _ => self.est(child, lvl),
                };
                cp.limit(input, offset_arg, count_arg)
            }
            Plan::Agg {
                group,
                hashed,
                aggs,
                sets,
                layout,
                split,
                grouped,
                grouping,
                child,
            } => {
                let input = self.est(child, lvl);
                let (trans, fin) = self.agg_costs(aggs, *split);
                if let Some(s) = sets {
                    // create_groupingsets_path: cost_agg per rollup, each
                    // with the HAVING quals.
                    let qc = self.qual_cost(merged.iter().copied());
                    let sel = if merged.is_empty() {
                        1.0
                    } else {
                        self.selectivity(&merged, lvl)
                    };
                    let entry = self.hash_entry_size(aggs, input.width);
                    let cost_agg = |strategy: &str, cols: usize, ng: f64, input: Est| -> Est {
                        let (mut startup, mut total);
                        if strategy == "Plain" {
                            startup = input.total
                                + trans.startup
                                + trans.per_tuple * input.rows
                                + fin.startup
                                + fin.per_tuple;
                            total = startup + cp.cpu_tuple_cost;
                        } else if strategy != "Hashed" {
                            startup = input.startup;
                            total = input.total
                                + trans.startup
                                + trans.per_tuple * input.rows
                                + cp.cpu_operator_cost * cols as f64 * input.rows
                                + fin.startup
                                + fin.per_tuple * ng
                                + cp.cpu_tuple_cost * ng;
                        } else {
                            startup = input.total
                                + trans.startup
                                + trans.per_tuple * input.rows
                                + cp.cpu_operator_cost * cols as f64 * input.rows
                                + fin.startup;
                            total = startup + fin.per_tuple * ng + cp.cpu_tuple_cost * ng;
                        }
                        let ng = if strategy == "Plain" { 1.0 } else { ng };
                        if strategy == "Hashed" || strategy == "Mixed" {
                            let (s, t) = cp.hashagg_spill(entry, ng, input.rows, input.width);
                            startup += s;
                            total += t;
                        }
                        let mut rows = ng;
                        if !merged.is_empty() {
                            startup += qc.startup;
                            total += qc.startup + rows * qc.per_tuple;
                            rows = clamp_row_est(rows * sel);
                        }
                        Est {
                            startup,
                            total,
                            rows,
                            width: 0,
                        }
                    };
                    let r = &s.rollups;
                    let mut e = cost_agg(s.strategy(), r[0].lens[0], r[0].num_groups, input);
                    let mut seen_sorted = r[0].hashed.is_none();
                    for x in &r[1..] {
                        let zero = Est {
                            startup: 0.0,
                            total: 0.0,
                            rows: input.rows,
                            width: input.width,
                        };
                        let a = if x.hashed.is_some() || !seen_sorted {
                            seen_sorted |= x.hashed.is_none();
                            let strat = if x.hashed.is_some() {
                                "Hashed"
                            } else {
                                "Sorted"
                            };
                            cost_agg(strat, x.lens[0], x.num_groups, zero)
                        } else {
                            let sorted = cp.sort(zero, None);
                            cost_agg("Sorted", x.lens[0], x.num_groups, sorted)
                        };
                        e.total += a.total;
                        e.rows += a.rows;
                    }
                    e
                } else if group.is_empty() && !grouped {
                    let startup = input.total
                        + trans.startup
                        + trans.per_tuple * input.rows
                        + fin.startup
                        + fin.per_tuple;
                    Est {
                        startup,
                        total: startup + cp.cpu_tuple_cost,
                        rows: 1.0,
                        width: 0,
                    }
                } else if hashed.is_some() {
                    // cost_agg, AGG_HASHED
                    let cols = group.iter().map(|k| k.col);
                    let ng = if layout.is_empty() {
                        self.distinct_groups(child, lvl, cols, input.rows)
                    } else if *split == AggSplit::Initial {
                        self.partial_groups(child, lvl, group, input.rows)
                    } else {
                        (self.partitionwise_final_groups(child, lvl, group))
                            .unwrap_or_else(|| self.groups(child, lvl, cols, input.rows))
                    };
                    let startup = input.total
                        + trans.startup
                        + trans.per_tuple * input.rows
                        + cp.cpu_operator_cost * group.len() as f64 * input.rows
                        + fin.startup;
                    let total = startup + fin.per_tuple * ng + cp.cpu_tuple_cost * ng;
                    let entry = self.hash_entry_size(aggs, input.width);
                    let (s, t) = cp.hashagg_spill(entry, ng, input.rows, input.width);
                    // a DISTINCT's: create_agg_path charges its input's
                    // target (evaluated again per group)
                    let mut tc = QualCost::default();
                    if layout.is_empty() && aggs.is_empty() {
                        let cols: Vec<Expr> = (0..ncols(child))
                            .filter_map(|i| out_col(child, i, lvl).map(|c| c.expr.into_owned()))
                            .collect();
                        tc = self.qual_cost(cols.iter());
                    }
                    Est {
                        startup: startup + s + tc.startup,
                        total: total + t + tc.startup + tc.per_tuple * ng,
                        rows: ng,
                        width: input.width,
                    }
                } else if aggs.is_empty() && grouping.is_empty() {
                    // cost_group
                    let ng = self.groups(child, lvl, group.iter().map(|k| k.col), input.rows);
                    Est {
                        startup: input.startup,
                        total: input.total + cp.cpu_operator_cost * input.rows * group.len() as f64,
                        rows: ng,
                        width: 0,
                    }
                } else {
                    let ng = match split {
                        AggSplit::Initial => self.partial_groups(child, lvl, group, input.rows),
                        _ => (self.partitionwise_final_groups(child, lvl, group)).unwrap_or_else(
                            || self.groups(child, lvl, group.iter().map(|k| k.col), input.rows),
                        ),
                    };
                    let total = input.total
                        + trans.startup
                        + trans.per_tuple * input.rows
                        + cp.cpu_operator_cost * group.len() as f64 * input.rows
                        + fin.startup
                        + fin.per_tuple * ng
                        + cp.cpu_tuple_cost * ng;
                    Est {
                        startup: input.startup,
                        total,
                        rows: ng,
                        width: 0,
                    }
                }
            }
            Plan::WindowAgg {
                funcs,
                partition,
                order,
                clause,
                child,
                ..
            } => {
                // matches costsize.c cost_windowagg
                let input = self.est(child, lvl);
                let mut per = QualCost::default();
                for f in funcs {
                    per.per_tuple += cp.function_cost(self.cat, f.winfnoid);
                    let ac = self.qual_cost(f.args.iter().chain(&f.aggfilter));
                    per.startup += ac.startup;
                    per.per_tuple += ac.per_tuple;
                }
                per.per_tuple += cp.cpu_operator_cost * (partition.len() + order.len()) as f64
                    + cp.cpu_tuple_cost;
                let startup = input.startup + per.startup;
                let total = input.total + per.startup + per.per_tuple * input.rows;
                let st =
                    self.window_startup_tuples(clause, partition, order, child, lvl, input.rows);
                Est {
                    startup: if st > 1.0 {
                        startup + (total - startup) / input.rows * (st - 1.0)
                    } else {
                        startup
                    },
                    total,
                    rows: input.rows,
                    width: input.width,
                }
            }
            Plan::Unique { keys, child } => {
                let input = self.est(child, lvl);
                // A UNION's groups are taken to be all its input rows.
                let union = match shown(child, lvl).p {
                    Plan::Sort { child, .. } => {
                        matches!(shown(child, lvl).p, Plan::Append { children, .. } if children.len() > 1)
                    }
                    Plan::Append {
                        children, merge, ..
                    } => !merge.is_empty() && children.len() > 1,
                    _ => false,
                };
                let ng = if union {
                    input.rows
                } else {
                    self.groups(child, lvl, keys.iter().map(|k| k.col), input.rows)
                };
                Est {
                    startup: input.startup,
                    total: input.total + cp.cpu_operator_cost * input.rows * keys.len() as f64,
                    rows: ng,
                    width: input.width,
                }
            }
            Plan::Append {
                children,
                merge,
                ordered,
                ..
            } if !merge.is_empty() || *ordered => {
                // create_merge_append_path + cost_merge_append, or
                // cost_append's ordered case (startup is the children's
                // sum); a LIMIT bounds the children's sorts (limit_tuples)
                let es: Vec<Est> = (children.iter())
                    .map(|c| match bound {
                        Some(_) if matches!(shown(c, lvl).p, Plan::Sort { .. }) => {
                            let e = self.est_bounded(c, lvl, bound);
                            self.memo.borrow_mut().insert(c as *const Plan, e);
                            e
                        }
                        _ => self.est(c, lvl),
                    })
                    .collect();
                let rows: f64 = es.iter().map(|e| e.rows).sum();
                let (mut startup, mut total) = es
                    .iter()
                    .fold((0.0, 0.0), |(s, t), e| (s + e.startup, t + e.total));
                if *ordered {
                    total += cp.cpu_tuple_cost * 0.5 * rows;
                } else if es.len() > 1 {
                    let n = es.len() as f64;
                    let cmp = 2.0 * cp.cpu_operator_cost;
                    let heap = cmp * n * n.log2();
                    startup += heap;
                    total += heap + rows * cmp * n.log2() + cp.cpu_tuple_cost * 0.5 * rows;
                }
                Est {
                    startup,
                    total,
                    rows,
                    width: es.first().map_or(0, |e| e.width),
                }
            }
            Plan::Append {
                children,
                parallel,
                aware: Some(first),
                ..
            } => {
                // cost_append's parallel-aware case
                let es: Vec<Est> = children.iter().map(|c| self.est(c, lvl)).collect();
                let w = *parallel;
                let div = cp.parallel_divisor(w);
                let (mut startup, mut total, mut rows) = (0.0, 0.0, 0.0);
                for (i, (c, e)) in children.iter().zip(&es).enumerate() {
                    if i == 0 {
                        startup = e.startup;
                    } else if i < w as usize {
                        startup = f64::min(startup, e.startup);
                    }
                    if i < *first {
                        rows += e.rows / div;
                    } else {
                        rows += e.rows * (cp.parallel_divisor(partial_workers(c)) / div);
                        total += e.total;
                    }
                    rows = clamp_row_est(rows);
                }
                // append_nonpartial_cost
                let n = (*first).min(es.len());
                if n > 0 {
                    let arrlen = (w as usize).min(n);
                    let mut arr: Vec<f64> = es[..arrlen].iter().map(|e| e.total).collect();
                    let mut min = arrlen - 1;
                    for e in &es[arrlen..n] {
                        arr[min] += e.total;
                        min = (0..arrlen).fold(0, |m, i| if arr[i] < arr[m] { i } else { m });
                    }
                    total += arr.iter().copied().fold(f64::MIN, f64::max);
                }
                Est {
                    startup,
                    total: total + cp.cpu_tuple_cost * 0.5 * rows,
                    rows,
                    width: es.first().map_or(0, |e| e.width),
                }
            }
            Plan::Append { children, .. } => {
                let es: Vec<Est> = children.iter().map(|c| self.est(c, lvl)).collect();
                let rows: f64 = es.iter().map(|e| e.rows).sum();
                Est {
                    startup: es.first().map_or(0.0, |e| e.startup),
                    total: es.iter().map(|e| e.total).sum::<f64>() + cp.cpu_tuple_cost * 0.5 * rows,
                    rows,
                    width: es.first().map_or(0, |e| e.width),
                }
            }
            Plan::SetOp {
                op,
                all,
                left,
                right,
                keys,
                hashed,
            } => {
                // generate_nonunion_paths + create_setop_path
                let l = self.est(left, lvl);
                let r = self.est(right, lvl);
                let groups = self.setop_groups(left, l.rows);
                let rows = match (op, all) {
                    (SetOpKind::Except, true) => l.rows,
                    (SetOpKind::Intersect, true) => l.rows.min(r.rows),
                    _ => groups,
                };
                let input = l.total
                    + r.total
                    + cp.cpu_operator_cost * (l.rows + r.rows) * keys.len() as f64;
                Est {
                    startup: if hashed.is_some() {
                        input
                    } else {
                        l.startup + r.startup
                    },
                    total: input + cp.cpu_operator_cost * rows,
                    rows,
                    width: l.width,
                }
            }
            Plan::RecursiveUnion { nonrec, rec, .. } => {
                let n = self.est(nonrec, lvl);
                let r = self.est(rec, lvl);
                let rows = n.rows + 10.0 * r.rows;
                Est {
                    startup: n.startup,
                    total: n.total + 10.0 * r.total + cp.cpu_tuple_cost * rows,
                    rows,
                    width: n.width.max(r.width),
                }
            }
            Plan::ProjectSet {
                srfs, child, qual, ..
            } => {
                let input = match child {
                    Some(c) => self.est(c, lvl),
                    None => Est {
                        startup: 0.0,
                        total: cp.cpu_tuple_cost,
                        rows: 1.0,
                        width: 0,
                    },
                };
                let srf_rows = srfs
                    .iter()
                    .map(|s| self.function_rows(s))
                    .fold(1.0, f64::max);
                let tc = self.qual_cost(srfs.iter().chain(qual));
                let rows = clamp_row_est(input.rows * srf_rows);
                Est {
                    startup: input.startup + tc.startup,
                    total: input.total
                        + tc.startup
                        + (cp.cpu_tuple_cost + tc.per_tuple) * input.rows
                        + (rows - input.rows) * cp.cpu_tuple_cost / 2.0,
                    rows,
                    width: input.width + self.width(srfs, lvl),
                }
            }
            // (the PlaceHolderVars' cost is the join target's)
            Plan::Project { tlist, child, .. } => {
                let i = self.est(child, lvl);
                let tc = self.qual_cost(tlist.iter().filter(|e| !matches!(e, Expr::Var(_))));
                Est {
                    startup: i.startup + tc.startup,
                    total: i.total + tc.startup + tc.per_tuple * i.rows,
                    rows: i.rows,
                    width: self.width(tlist, lvl),
                }
            }
            Plan::Result { tlist, qual, child } => {
                let qc = self.qual_cost(qual.iter());
                let one = qc.startup + qc.per_tuple;
                match child {
                    Some(c) => {
                        let i = self.est(c, lvl);
                        Est {
                            startup: i.startup + one,
                            total: i.total + one,
                            rows: i.rows,
                            width: self.width(tlist, lvl),
                        }
                    }
                    None => {
                        let tc = self.qual_cost(tlist.iter());
                        // create_minmaxagg_path: the MIN/MAX InitPlans are
                        // the path's own cost (not SS_charge_for_initplans')
                        let mut sps = Vec::new();
                        for e in tlist.iter().chain(qual) {
                            subplans(e, &mut sps);
                        }
                        sps.retain(|s| is_minmax_init_plan(s));
                        sps.sort_by_key(|s| s.plan_id);
                        sps.dedup_by_key(|s| s.plan_id);
                        let mm: f64 = sps.iter().map(|s| self.est(&s.plan, s.level).total).sum();
                        let startup = mm + one + tc.startup;
                        Est {
                            startup,
                            total: startup + cp.cpu_tuple_cost + tc.per_tuple,
                            rows: 1.0,
                            width: self.width(tlist, lvl),
                        }
                    }
                }
            }
            Plan::ModifyTable {
                child, returning, ..
            } => {
                let i = self.est(child, lvl);
                Est {
                    startup: i.startup,
                    total: i.total,
                    rows: if returning.is_empty() { 0.0 } else { i.rows },
                    // (the subplan's rows)
                    width: if returning.is_empty() { 0 } else { i.width },
                }
            }
        };
        // (the planner's width of its join relation's target)
        if let Plan::NestLoop {
            size: Some((_, w)), ..
        }
        | Plan::HashJoin {
            size: Some((_, w)), ..
        }
        | Plan::MergeJoin {
            size: Some((_, w)), ..
        } = p
        {
            e.width = *w;
        }
        if let Plan::Append {
            children,
            apprelid,
            relid,
            ..
        } = sh.exact.unwrap_or(p)
            && *apprelid > 0
            && *relid != 0
        {
            self.append_rel(children, lvl, *apprelid, *relid);
        } else if let Plan::Append { apprelid, .. } = sh.exact.unwrap_or(p)
            && *apprelid > 0
        {
            // a UNION ALL appendrel: no statistics, but its size
            // (set_append_rel_size: rel->tuples = parent_rows)
            // (not a table's own scan wrapped in a one-child Append)
            (self.rels.borrow_mut())
                .entry((lvl, *apprelid))
                .or_insert((e.rows, e.rows, 0));
        } else if let Plan::Append {
            children,
            apprelid: 0,
            ..
        } = sh.exact.unwrap_or(p)
        {
            self.pw_join_rels(children, lvl);
        }
        let quals_done = matches!(
            p,
            Plan::SeqScan { .. }
                | Plan::ValuesScan { .. }
                | Plan::FunctionScan { .. }
                | Plan::TableFuncScan { .. }
                | Plan::SubqueryScan { .. }
                | Plan::CteScan { .. }
                | Plan::WorkTableScan { .. }
                | Plan::NestLoop { .. }
                | Plan::HashJoin { .. }
                | Plan::MergeJoin { .. }
                | Plan::Agg { sets: Some(_), .. }
        );
        if !quals_done && !merged.is_empty() {
            let qc = self.qual_cost(merged.iter().copied());
            e.startup += qc.startup;
            e.total += qc.startup + e.rows * qc.per_tuple;
            e.rows = clamp_row_est(e.rows * self.selectivity(&merged, lvl));
        }
        if let Plan::Agg {
            group,
            aggs,
            child,
            split: AggSplit::Initial,
            ..
        } = p
        {
            // the partial grouping target: the group columns and the
            // aggregates' (serialized) transition values
            let keys: Vec<Expr> = (group.iter())
                .filter_map(|k| out_col(child, k.col, lvl).map(|c| c.expr.into_owned()))
                .collect();
            let aw: i32 = (aggs.iter())
                .map(|a| {
                    let t = self.cat.aggregate(a.aggfnoid).map_or(0, |ag| {
                        if ag.aggtranstype == 2281 && ag.aggserialfn != 0 {
                            types::typoid::BYTEA
                        } else {
                            ag.aggtranstype
                        }
                    });
                    cost::typavgwidth(self.cat, t, -1)
                })
                .sum();
            e.width = self.width(&keys, lvl) + aw;
        }
        if let Some((tl, _, plvl)) = sh.proj {
            // (a pushed grouping's target is in the scan's own cost)
            if !matches!(p, Plan::ForeignRel { tlist, .. } if !tlist.is_empty()) {
                // create_agg_path: the grouping target's expressions cost
                // what they compute, a grouping expression included
                let grouped: Vec<Expr>;
                let tl = match p {
                    Plan::Agg { group, child, .. } => {
                        fn deep(e: &Expr, f: &dyn Fn(&Var) -> Option<Expr>) -> Expr {
                            if let Expr::Var(v) = e
                                && let Some(x) = f(v)
                            {
                                return x;
                            }
                            let mut out = e.clone();
                            for c in out.children_mut() {
                                *c = deep(c, f);
                            }
                            out
                        }
                        let f = |v: &Var| {
                            (v.varno == AGG_VARNO
                                && v.varattno > 0
                                && v.varattno as usize <= group.len())
                            .then(|| group_col(child, v.varattno as usize - 1, lvl))
                            .flatten()
                            .map(|c| c.expr.into_owned())
                        };
                        grouped = tl.iter().map(|t| deep(t, &f)).collect();
                        &grouped[..]
                    }
                    _ => tl,
                };
                let tc = self.qual_cost(tl.iter());
                e.startup += tc.startup;
                e.total += tc.startup + tc.per_tuple * e.rows;
            }
            // a dummy scan has an empty reltarget (set_dummy_rel_pathlist),
            // kept unless a projection computes something
            if !matches!(p, Plan::Dummy { relids, .. } if relids.len() == 1)
                || tl.iter().any(|e| !matches!(e, Expr::Var(_)))
            {
                // an Agg's grouping columns are its input's
                let tl: Vec<Expr> = match p {
                    Plan::Agg { group, child, .. } => (tl.iter())
                        .map(|t| match t {
                            Expr::Var(v)
                                if v.varno == AGG_VARNO
                                    && v.varattno > 0
                                    && v.varattno as usize <= group.len() =>
                            {
                                group_col(child, v.varattno as usize - 1, lvl)
                                    .map_or_else(|| t.clone(), |c| c.expr.into_owned())
                            }
                            _ => t.clone(),
                        })
                        .collect(),
                    _ => tl.to_vec(),
                };
                e.width = self.width(&tl, lvl);
            }
            // a projection over a folded Subquery Scan: the scan's target
            // isn't all its subquery's columns in order (set_subquery_pathlist
            // trivial_pathtarget), so cost_subqueryscan charges a tuple's
            // cost (setrefs.c removes the scan, its parent taking a
            // physical target list); the width is that target's
            if plvl != lvl {
                e.total += cp.cpu_tuple_cost * e.rows;
                e.width = self.width(tl, plvl);
            }
        }
        for (r, l) in [(Some(raw), lvl0), (sh.top, lvl)] {
            if let Some(r) = r
                && self.roots.contains(&(r as *const Plan))
            {
                let c = self.initplan_charge(r, l);
                e.startup += c;
                e.total += c;
            }
        }
        e
    }

    /// `cost_rescan` of `p` (as shown), estimated `e`.
    pub(crate) fn rescan(&self, p: &'a Plan, e: Est, lvl: usize) -> (f64, f64) {
        self.cp.rescan(shown(p, lvl).p, e)
    }

    /// `calc_joinrel_size_estimate`: the rows of a join of `o` and `i`
    /// rows with the join's own clauses `jquals` and those pushed down to
    /// it `pquals`.
    /// `rhs`: the relations of a semi or anti join's RHS (or of the
    /// unique-ified side), `rhs_rows` its rows (before unique-ification).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn join_rows(
        &self,
        jointype: JoinType,
        o: f64,
        i: f64,
        jquals: &[&Expr],
        pquals: &[&Expr],
        rhs: &BTreeSet<usize>,
        rhs_rows: f64,
        lvl: usize,
    ) -> f64 {
        let semi = |lhs: f64, qs: &[&Expr]| lhs * self.semi_sel(qs, rhs, rhs_rows, lvl);
        let all: Vec<&Expr> = jquals.iter().chain(pquals).copied().collect();
        let n = match jointype {
            JoinType::Semi | JoinType::UniqueInner | JoinType::UniqueInnerPartial => {
                return clamp_row_est(semi(o, &all));
            }
            JoinType::RightSemi | JoinType::UniqueOuter => return clamp_row_est(semi(i, &all)),
            JoinType::Anti => o - semi(o, jquals),
            JoinType::RightAnti => i - semi(i, jquals),
            _ => {
                let base = o * i * self.selectivity(jquals, lvl);
                match jointype {
                    JoinType::Left => base.max(o),
                    JoinType::Right => base.max(i),
                    JoinType::Full => base.max(o).max(i),
                    _ => base,
                }
            }
        };
        clamp_row_est(n * self.selectivity(pquals, lvl))
    }

    /// `clauselist_selectivity` of a semi or anti join's quals: the
    /// fraction of LHS rows with a match in `rhs` (`rhs_rows` rows).
    pub(crate) fn semi_sel(
        &self,
        quals: &[&Expr],
        rhs: &BTreeSet<usize>,
        rhs_rows: f64,
        lvl: usize,
    ) -> f64 {
        let rels = self.rels.borrow();
        let col = |v: &Var| self.col_stat(&rels, lvl, v);
        let rows = |v: &Var| rels.get(&(lvl, v.varno)).map(|r| r.1);
        cost::semi_selectivity(
            self.cat,
            quals,
            &col,
            &|v| rhs.contains(&v.varno),
            &rows,
            rhs_rows,
        )
    }

    /// The semi join RHS a join node of `jointype` has (its relations and
    /// rows before unique-ification), if any.
    fn semi_rhs(
        &self,
        jointype: JoinType,
        outer: &'a Plan,
        inner: &'a Plan,
        o: Est,
        i: Est,
        lvl: usize,
    ) -> (BTreeSet<usize>, f64) {
        let (side, e) = match jointype {
            JoinType::Semi
            | JoinType::Anti
            | JoinType::UniqueInner
            | JoinType::UniqueInnerPartial => (inner, i),
            JoinType::RightSemi | JoinType::RightAnti | JoinType::UniqueOuter => (outer, o),
            _ => return (BTreeSet::new(), 0.0),
        };
        let rels = side.layout().iter().map(|l| l.0).collect();
        let rows = match jointype {
            JoinType::UniqueInner | JoinType::UniqueOuter | JoinType::UniqueInnerPartial => {
                let mut p = side;
                loop {
                    match shown(p, lvl).p {
                        Plan::Hash { child, .. }
                        | Plan::Material { child, .. }
                        | Plan::Memoize { child, .. }
                        | Plan::Sort { child, .. } => p = child,
                        Plan::Agg { child, .. } | Plan::Unique { child, .. } => {
                            break self.est(child, lvl).rows;
                        }
                        _ => break e.rows,
                    }
                }
            }
            _ => e.rows,
        };
        (rels, rows)
    }

    /// The `SemiAntiJoinFactors` a join node's cost uses: for SEMI and
    /// ANTI joins and one with a unique-ified inner side (`jq` the join
    /// quals, `fq` those pushed down to it).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn join_factors(
        &self,
        jointype: JoinType,
        jq: &[&Expr],
        fq: &[&Expr],
        rhs: &BTreeSet<usize>,
        rhs_rows: f64,
        inner_rows: f64,
        lvl: usize,
    ) -> Option<(f64, f64)> {
        match jointype {
            JoinType::Anti => Some(self.semi_factors(jq, rhs, rhs_rows, inner_rows, lvl)),
            JoinType::Semi | JoinType::UniqueInner => {
                let all: Vec<&Expr> = jq.iter().chain(fq).copied().collect();
                Some(self.semi_factors(&all, rhs, rhs_rows, inner_rows, lvl))
            }
            _ => None,
        }
    }

    /// `compute_semi_anti_join_factors`: (`outer_match_frac`,
    /// `match_count`) of a semi or anti join (or one with a unique inner
    /// side) whose RHS is `rhs` (`rhs_rows` rows; the inner side has
    /// `inner_rows`).
    pub(crate) fn semi_factors(
        &self,
        quals: &[&Expr],
        rhs: &BTreeSet<usize>,
        rhs_rows: f64,
        inner_rows: f64,
        lvl: usize,
    ) -> (f64, f64) {
        let jselec = self.semi_sel(quals, rhs, rhs_rows, lvl);
        let nselec = self.selectivity(quals, lvl);
        let avgmatch = if jselec > 0.0 {
            (nselec * inner_rows / jselec).max(1.0)
        } else {
            1.0
        };
        (jselec, avgmatch)
    }

    /// A hash join's estimate and batches: `hashclauses` with inner sides
    /// `keys`, the other quals evaluated at the join `others`, `rows` the
    /// join's rows.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn hashjoin_est(
        &self,
        o: Est,
        i: Est,
        hashclauses: &[&'a Expr],
        others: &[&'a Expr],
        keys: &[&Expr],
        rows: f64,
        sc: cost::SemiCost,
        sel: f64,
        lvl: usize,
    ) -> (Est, f64) {
        let hqc = self.qual_cost(hashclauses.iter().copied());
        let oqc = self.qual_cost(others.iter().copied());
        // approx_tuple_count (`sel`: [`Self::clause_sels`] of the hash clauses)
        let tuples = clamp_row_est(sel * o.rows * i.rows);
        let (mv_bucket, other) = cost::multivariate_bucketsize(self.cat, keys, &|varno| {
            let r = self.rels.borrow().get(&(lvl, varno))?.2;
            (r != 0).then_some(r)
        });
        let bucket = |nb: f64| {
            (other.iter())
                .map(|&k| self.bucketsize(keys[k], nb, lvl))
                .fold((mv_bucket, 1.0), |(b, m): (f64, f64), (tb, tm)| {
                    (b.min(tb), if tm > 0.0 { m.min(tm) } else { m })
                })
        };
        self.cp
            .hashjoin_ex(o, i, hashclauses.len(), &bucket, hqc, oqc, tuples, rows, sc)
    }

    /// A merge join's estimates with the inner side read directly and
    /// through a Material, and whether the Material looks cheaper
    /// ([`Params::mergejoin`]): `o` and `i` are the inputs as joined
    /// (sorted), `others` the quals evaluated at the join besides the
    /// merge clauses, `rows` the join's rows, `scansel` the inputs' scan
    /// fractions ([`Self::merge_scansel`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mergejoin_est(
        &self,
        o: Est,
        i: Est,
        mergeclauses: &[&'a Expr],
        others: &[&'a Expr],
        rows: f64,
        no_rescan: bool,
        scansel: (f64, f64, f64, f64),
        sel: f64,
    ) -> (Est, Est, bool) {
        let tuples = clamp_row_est(sel * o.rows * i.rows);
        self.cp.mergejoin_ex(
            o,
            i,
            self.qual_cost(mergeclauses.iter().copied()),
            self.qual_cost(others.iter().copied()),
            tuples,
            rows,
            no_rescan,
            scansel,
        )
    }

    /// initial_cost_mergejoin's `mergejoinscansel` of the first merge
    /// clause `clause` (sorted by `strategy`: btree opfamily, descending,
    /// nulls first): the fractions of the outer and inner inputs read
    /// before the first join pair and through the last (outer start,
    /// outer end, inner start, inner end); an outer join's preserved side
    /// is read whole.
    pub(crate) fn merge_scansel(
        &self,
        clause: Option<&Expr>,
        outer_is_left: bool,
        strategy: (storage::Oid, bool, bool),
        jointype: JoinType,
        lvl: usize,
    ) -> (f64, f64, f64, f64) {
        let whole = (0.0, 1.0, 0.0, 1.0);
        let Some(Expr::Op(op)) = clause else {
            return whole;
        };
        if jointype == JoinType::Full {
            return whole;
        }
        let rels = self.rels.borrow();
        let col = |v: &Var| self.col_stat(&rels, lvl, v);
        let (family, reverse, nulls_first) = strategy;
        let (ls, le, rs, re) = crate::plan::selfuncs::mergejoinscansel(
            self.cat,
            op,
            family,
            reverse,
            nulls_first,
            &col,
        );
        let mut sel = if outer_is_left {
            (ls, le, rs, re)
        } else {
            (rs, re, ls, le)
        };
        match jointype {
            JoinType::Left | JoinType::Anti => (sel.0, sel.1) = (0.0, 1.0),
            JoinType::Right | JoinType::RightAnti => (sel.2, sel.3) = (0.0, 1.0),
            _ => {}
        }
        sel
    }

    /// `estimate_hash_bucket_stats` without statistics: the fraction of
    /// the inner rows in the bucket of a value of `key`.
    fn bucketsize(&self, key: &Expr, nbuckets: f64, lvl: usize) -> (f64, f64) {
        let vs = key.vars();
        let rels = self.rels.borrow();
        let rel = vs
            .first()
            .filter(|v| vs.iter().all(|x| x.varno == v.varno))
            .and_then(|v| rels.get(&(lvl, v.varno)));
        let relid = rel.map_or(0, |r| r.2);
        let stat = |unique: bool| {
            rel.map(|r| cost::ColStat {
                tuples: r.0,
                unique,
                relid,
                ..Default::default()
            })
        };
        let mut mcv_freq = 0.0;
        let (mut nd, isdefault) = match (cost::strip(key), vs.first()) {
            (Expr::Var(v), _) => {
                let st = self.col_stat(&rels, lvl, v);
                if let Some(s) = st.filter(|s| s.stats.is_some()) {
                    use crate::analyzestats::{STATISTIC_KIND_HISTOGRAM, STATISTIC_KIND_MCV};
                    use crate::plan::selfuncs::slot_numbers as slot;
                    if let Some(m) = slot(self.cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV) {
                        mcv_freq = m.first().copied().unwrap_or(0.0);
                    } else if slot(self.cat, s.relid, s.attno, s.inh, STATISTIC_KIND_HISTOGRAM)
                        .is_some()
                        && let Some(r) = rel.filter(|r| r.0 > 0.0)
                    {
                        mcv_freq = 1.0 / r.0;
                    }
                }
                cost::numdistinct_ex(v, st)
            }
            (_, Some(v)) => {
                let fake = Var {
                    varattno: 1,
                    vartype: key.typ(),
                    ..(*v).clone()
                };
                cost::numdistinct_ex(&fake, stat(false))
            }
            _ => (cost::DEFAULT_NUM_DISTINCT, true),
        };
        if isdefault {
            return (f64::max(0.1, mcv_freq), mcv_freq);
        }
        if let Some(r) = rel
            && r.0 > 0.0
        {
            nd = clamp_row_est(nd * r.1 / r.0);
        }
        let estfract = if nd > nbuckets {
            1.0 / nbuckets
        } else {
            1.0 / nd
        };
        (estfract.max(mcv_freq), mcv_freq)
    }

    /// `SS_charge_for_initplans`: the cost of the level's InitPlans.
    fn initplan_charge(&self, root: &'a Plan, lvl: usize) -> f64 {
        let mut c = 0.0;
        for &id in self.level_ctes.get(lvl).copied().unwrap_or_default() {
            if let Some((p, l)) = self.ctes.get(id).copied().flatten() {
                c += self.est(p, l).total;
            }
        }
        let mut inits = Vec::new();
        self.init_plans(root, lvl, &mut inits);
        for sp in inits.into_iter().filter(|s| !is_minmax_init_plan(s)) {
            c += self.est(&sp.plan, sp.level).total;
        }
        c
    }

    /// `hash_agg_entry_size` for aggregates `aggs` over input rows of
    /// `width`, with `get_agg_clause_costs`' transition space.
    /// ponytail: one transition state per aggregate (no sharing).
    pub(crate) fn hash_entry_size(&self, aggs: &[Aggref], width: i32) -> usize {
        let mut space = 0;
        for a in aggs {
            let Some(ag) = self.cat.aggregate(a.aggfnoid) else {
                continue;
            };
            let t = ag.aggtranstype;
            if t == 2281 {
                // INTERNAL: the declared size or ALLOCSET_DEFAULT_INITSIZE
                space += if ag.aggtransspace > 0 {
                    ag.aggtransspace as usize
                } else {
                    8192
                };
            } else if !self.cat.typ(t).is_some_and(|ty| ty.typbyval) {
                let w = if ag.aggtransspace > 0 {
                    ag.aggtransspace
                } else if self
                    .cat
                    .proc(ag.aggtransfn)
                    .is_some_and(|p| p.proname == "array_append")
                {
                    // ALLOCSET_SMALL_INITSIZE
                    1024
                } else {
                    cost::typavgwidth(self.cat, t, -1)
                };
                space += ((w as usize + 7) & !7) + 16;
            }
        }
        cost::hash_agg_entry_size(aggs.len(), width, space)
    }

    /// The groups a de-duplication of `child`'s rows on `cols` expects:
    /// every row distinct over grouping (`create_final_distinct_paths`) or
    /// over a UNION's inputs (`generate_union_paths`), else
    /// `estimate_num_groups`.
    pub(crate) fn distinct_groups(
        &self,
        child: &'a Plan,
        lvl: usize,
        cols: impl Iterator<Item = usize>,
        input_rows: f64,
    ) -> f64 {
        let sh = shown(child, lvl);
        match sh.p {
            Plan::Agg { .. } if sh.lvl == lvl => input_rows,
            Plan::Append { children, .. } if children.len() > 1 => input_rows,
            _ => self.groups(child, lvl, cols, input_rows),
        }
    }

    /// A semi join RHS made unique (`create_final_unique_paths`) on
    /// `keys` from `input` (sorted already, for a Unique): a hashed Agg
    /// (`cost_agg` `AGG_HASHED`) or a Unique (`create_unique_path`).
    pub(crate) fn unique_est(&self, input: Est, keys: &[&Expr], hashed: bool, lvl: usize) -> Est {
        let rels = self.rels.borrow();
        let ng = cost::num_groups(self.cat, keys, input.rows, &|v| {
            self.group_rel(&rels, lvl, v)
        });
        let cp = self.cp;
        let n = keys.len() as f64;
        if !hashed {
            return Est {
                startup: input.startup,
                total: input.total + cp.cpu_operator_cost * input.rows * n,
                rows: ng,
                width: input.width,
            };
        }
        let startup = input.total + cp.cpu_operator_cost * n * input.rows;
        let total = startup + cp.cpu_tuple_cost * ng;
        let entry = self.hash_entry_size(&[], input.width);
        let (s, t) = cp.hashagg_spill(entry, ng, input.rows, input.width);
        Est {
            startup: startup + s,
            total: total + t,
            rows: ng,
            width: input.width,
        }
    }

    /// `get_agg_clause_costs` of `aggs` by `split`: their transition and
    /// final costs.
    pub(crate) fn agg_costs(
        &self,
        aggs: impl IntoIterator<Item = &'a Aggref>,
        split: AggSplit,
    ) -> (QualCost, QualCost) {
        let cp = &self.cp;
        let mut trans = QualCost::default();
        let mut fin = QualCost::default();
        for a in aggs {
            if let Some(ag) = self.cat.aggregate(a.aggfnoid) {
                let f = |f: storage::Oid| {
                    if f != 0 {
                        cp.function_cost(self.cat, f)
                    } else {
                        0.0
                    }
                };
                match split {
                    AggSplit::Final => trans.per_tuple += f(ag.aggcombinefn) + f(ag.aggdeserialfn),
                    _ => trans.per_tuple += f(ag.aggtransfn),
                }
                match split {
                    AggSplit::Initial => fin.per_tuple += f(ag.aggserialfn),
                    _ => fin.per_tuple += f(ag.aggfinalfn),
                }
            }
            if split == AggSplit::Final {
                continue;
            }
            let ac = self.qual_cost(a.args.iter().map(|t| &t.expr).chain(&a.aggfilter));
            trans.startup += ac.startup;
            trans.per_tuple += ac.per_tuple;
            // direct arguments: like the final function's
            let dc = self.qual_cost(&a.aggdirectargs);
            fin.startup += dc.startup;
            fin.per_tuple += dc.per_tuple;
        }
        (trans, fin)
    }

    /// `estimate_num_groups` of `exprs` over `input_rows`, and whether a
    /// default guess went into it (`SELFLAG_USED_DEFAULT`).
    pub(crate) fn num_groups(&self, exprs: &[&Expr], input_rows: f64, lvl: usize) -> (f64, bool) {
        let rels = self.rels.borrow();
        let info = |v: &Var| self.group_rel(&rels, lvl, v);
        let default = (exprs.iter())
            .flat_map(|e| e.vars())
            .any(|v| cost::numdistinct_ex(v, info(v).map(|i| i.3)).1);
        (
            cost::num_groups(self.cat, exprs, input_rows, &info),
            default,
        )
    }

    /// costsize.c `get_windowclause_startup_tuples`: the input rows a
    /// WindowAgg reads before its first output row.
    fn window_startup_tuples(
        &self,
        wc: &WindowClause,
        partition: &[SortKey],
        order: &[SortKey],
        child: &'a Plan,
        lvl: usize,
        input_rows: f64,
    ) -> f64 {
        use parser::ast::*;
        let fo = wc.frame_options;
        let partition_tuples = if partition.is_empty() {
            input_rows
        } else {
            input_rows / self.groups(child, lvl, partition.iter().map(|k| k.col), input_rows)
        };
        let peer_tuples = if order.is_empty() {
            1.0
        } else {
            partition_tuples
                / self.groups(child, lvl, order.iter().map(|k| k.col), partition_tuples)
        };
        let ret = if fo & FRAMEOPTION_END_UNBOUNDED_FOLLOWING != 0 {
            partition_tuples
        } else if fo & FRAMEOPTION_END_CURRENT_ROW != 0 {
            if fo & FRAMEOPTION_ROWS != 0 {
                1.0
            } else if order.is_empty() {
                partition_tuples
            } else {
                peer_tuples
            }
        } else if fo & FRAMEOPTION_END_OFFSET_FOLLOWING != 0 {
            let guess = partition_tuples / peer_tuples * cost::DEFAULT_INEQ_SEL;
            let n = match &wc.end_offset {
                Some(Expr::Const(c)) => match &c.value {
                    None => 1.0,
                    Some(v) => match c.consttype {
                        types::typoid::INT2 => v.as_i16() as f64,
                        types::typoid::INT4 => v.as_i32() as f64,
                        types::typoid::INT8 => v.as_i64() as f64,
                        _ => guess,
                    },
                },
                _ => guess,
            };
            if fo & FRAMEOPTION_ROWS != 0 {
                n + 1.0
            } else {
                peer_tuples * (n + 1.0)
            }
        } else {
            1.0
        };
        let ret = if partition.is_empty() && order.is_empty() {
            ret.min(partition_tuples)
        } else {
            (ret + 1.0).min(partition_tuples)
        };
        clamp_row_est(ret)
    }

    /// `estimate_num_groups` over output columns `cols` of `child`.
    pub(crate) fn groups(
        &self,
        child: &'a Plan,
        lvl: usize,
        cols: impl Iterator<Item = usize>,
        input_rows: f64,
    ) -> f64 {
        let cs: Vec<_> = cols.filter_map(|c| group_col(child, c, lvl)).collect();
        let exprs: Vec<&Expr> = cs.iter().map(|c| &*c.expr).collect();
        let rels = self.rels.borrow();
        cost::num_groups(self.cat, &exprs, input_rows, &|v| {
            self.group_rel(&rels, lvl, v)
        })
    }

    /// The finished level `lvl`'s inheritance members (or the current
    /// one's).
    fn members_at(&self, lvl: usize) -> Option<&'a crate::plan::InhMembers> {
        match lvl {
            usize::MAX => self.members_cur,
            _ => self.members.get(lvl).copied(),
        }
    }

    /// [`Self::groups`] of an incremental sort's presorted keys
    /// (`cost_incremental_sort`): a pathkey's class's first member, so an
    /// inheritance member's column as its parent's (child members aren't
    /// in `ec_members`).
    // ponytail: the column's own parent, not the class's first member
    fn presorted_groups(
        &self,
        child: &'a Plan,
        lvl: usize,
        cols: impl Iterator<Item = usize>,
        input_rows: f64,
    ) -> f64 {
        let cs: Vec<_> = cols.filter_map(|c| group_col(child, c, lvl)).collect();
        let members = self.members_at(lvl);
        let exprs: Vec<Expr> = (cs.iter())
            .map(|c| match (cost::strip(&c.expr), members) {
                (Expr::Var(v), Some(m)) if v.varlevelsup == 0 => match m.get(&v.varno) {
                    Some((p, relid, attmap)) => {
                        let mut rels = self.rels.borrow_mut();
                        if let std::collections::hash_map::Entry::Vacant(e) = rels.entry((lvl, *p))
                        {
                            let t =
                                (self.cat.rel(*relid)).map_or(0.0, |r| r.reltuples.max(0.0) as f64);
                            e.insert((t, t, *relid));
                            self.inh_rels.borrow_mut().insert((lvl, *p));
                        }
                        let a = (attmap.iter().position(|&x| x == v.varattno))
                            .map_or(v.varattno, |k| k as i16 + 1);
                        Expr::Var(Var {
                            varno: *p,
                            varattno: a,
                            ..v.clone()
                        })
                    }
                    None => (*c.expr).clone(),
                },
                _ => (*c.expr).clone(),
            })
            .collect();
        let refs: Vec<&Expr> = exprs.iter().collect();
        let rels = self.rels.borrow();
        cost::num_groups(self.cat, &refs, input_rows, &|v| {
            self.group_rel(&rels, lvl, v)
        })
    }

    /// A Finalize Agg's groups over an Append of the Partial Aggs of one
    /// partitioned table's partitions (partitionwise aggregation): the
    /// grouped rel's estimate, from the parent's statistics and rows
    /// (create_ordinary_grouping_paths' `dNumGroups`), not its input's.
    fn partitionwise_final_groups(
        &self,
        child: &'a Plan,
        lvl: usize,
        group: &[SortKey],
    ) -> Option<f64> {
        let mut c = child;
        while let Plan::Sort { child, .. } = c {
            c = child;
        }
        let Plan::Append {
            children,
            apprelid: 0,
            ..
        } = c
        else {
            return None;
        };
        // each member: a Partial Agg over a partition's scan
        let (mut tuples, mut rows, mut parent) = (0.0, 0.0, None);
        let mut first = None;
        for m in children {
            let Plan::Agg {
                split: AggSplit::Initial,
                child,
                ..
            } = m
            else {
                return None;
            };
            let mut s: &Plan = child;
            while let Plan::Result { child: Some(x), .. }
            | Plan::Project { child: x, .. }
            | Plan::Sort { child: x, .. } = s
            {
                s = x;
            }
            let (Plan::SeqScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. }) = s
            else {
                return None;
            };
            let r = *self.rels.borrow().get(&(lvl, *scanrelid))?;
            let p = self.cat.partition_parent(r.2)?;
            if *parent.get_or_insert(p) != p {
                return None;
            }
            first.get_or_insert((*scanrelid, r.2));
            tuples += r.0;
            rows += r.1;
        }
        let (parent, (rti, relid)) = (parent?, first?);
        // the keys as the parent's Vars
        let mut keys = Vec::new();
        for k in group {
            let col = group_col(&children[0], k.col, lvl)?;
            let Expr::Var(v) = cost::strip(&col.expr) else {
                return None;
            };
            if v.varno != rti {
                return None;
            }
            let name = &self.cat.attribute(relid, v.varattno)?.attname;
            let pa = self.cat.attribute_by_name(parent, name)?;
            keys.push(Expr::Var(Var {
                varno: usize::MAX,
                varattno: pa.attnum,
                ..v.clone()
            }));
        }
        let exprs: Vec<&Expr> = keys.iter().collect();
        let st = |v: &Var| {
            let st = cost::ColStat::of(self.cat, parent, v.varattno, tuples, false);
            Some((v.varno, tuples, rows, st.inherited(self.cat), parent))
        };
        Some(cost::num_groups(self.cat, &exprs, rows, &st))
    }

    /// [`Self::groups`] of a Partial Agg's keys (eager aggregation): a key
    /// equal by an inner join clause below to an earlier key of another
    /// relation counts once (`add_unique_group_var`'s `exprs_known_equal`).
    // ponytail: keeps the earlier key, not the one with fewer distinct values
    fn partial_groups(&self, child: &'a Plan, lvl: usize, group: &[SortKey], rows: f64) -> f64 {
        let pairs = join_equal_pairs(self.cat, child);
        let equal = |a: (usize, i16), b: (usize, i16)| join_equal(&pairs, a, b);
        let cs: Vec<_> = (group.iter())
            .filter_map(|k| group_col(child, k.col, lvl))
            .collect();
        // (exprs_known_equal ignores child members: inheritance members'
        // columns never count once)
        let members = self.members_at(lvl);
        let member = |v: &Var| members.is_some_and(|m| m.contains_key(&v.varno));
        let mut exprs: Vec<&Expr> = Vec::new();
        for c in &cs {
            let e = &*c.expr;
            let dup = matches!(cost::strip(e), Expr::Var(v) if !member(v) && exprs.iter().any(|x| {
                matches!(cost::strip(x), Expr::Var(w) if w.varno != v.varno
                    && equal((w.varno, w.varattno), (v.varno, v.varattno)))
            }));
            if !dup {
                exprs.push(e);
            }
        }
        let rels = self.rels.borrow();
        cost::num_groups(self.cat, &exprs, rows, &|v| self.group_rel(&rels, lvl, v))
    }

    /// A grouping Var's relation (`cost::RelInfo`).
    fn group_rel(
        &self,
        rels: &HashMap<(usize, usize), RelStat>,
        lvl: usize,
        v: &Var,
    ) -> Option<cost::GroupRelInfo<'a>> {
        let r = rels.get(&(lvl, v.varno))?;
        Some((v.varno, r.0, r.1, self.col_stat(rels, lvl, v)?, r.2))
    }

    /// `build_setop_child_paths`' group estimate of a set operation input
    /// of `rows` rows (`set_op_child`'s Result over a Subquery Scan): a
    /// leaf query's `estimate_num_groups` over its own target list, at its
    /// level, unless it groups or aggregates; else its rows.
    pub(crate) fn setop_groups(&self, input: &'a Plan, rows: f64) -> f64 {
        if let Plan::Result { child: Some(c), .. } = input
            && let Plan::SubqueryScan {
                child,
                ncols,
                level: Some(l),
                ..
            } = &**c
            && !groups_or_aggs(child)
        {
            return self.groups(child, *l, 0..*ncols, rows);
        }
        rows
    }

    /// The rows a set-returning function call returns (`prorows`, or
    /// `generate_series` over integer constants, like its support
    /// function).
    fn function_rows(&self, e: &Expr) -> f64 {
        let Expr::Func(f) = e else {
            return 1.0;
        };
        let mut f = f.clone();
        if !self.phv_consts.is_empty() {
            for a in &mut f.args {
                if let Expr::Param(p) = a
                    && p.paramkind == ParamKind::Exec
                    && let Some(c) = self.phv_consts.get(&p.paramid)
                {
                    *a = c.clone();
                }
            }
        }
        let Some(p) = self.cat.proc(f.funcid) else {
            return 1.0;
        };
        if !p.proretset {
            return 1.0;
        }
        // an extension's support function: SupportRequestRows
        if let Some(s) = crate::plan::support::ext_support(self.cat, f.funcid)
            && let Some(rows) = crate::plan::support::with_call(
                self.cat,
                f.funcid,
                &f.args,
                f.inputcollid,
                &crate::plan::support::no_col,
                crate::plan::support::CPU_OPERATOR_COST,
                |cx, c| s.rows(cx, c),
            )
        {
            return clamp_row_est(rows);
        }
        // matches arrayfuncs.c array_unnest_support (unnest(anyarray))
        if f.funcid == 2331
            && let [a] = &f.args[..]
        {
            return clamp_row_est(cost::estimate_array_length(a));
        }
        if p.proname == "generate_series"
            && matches!(f.args.len(), 3 | 4)
            && let (Expr::Const(a1), Expr::Const(a2), Expr::Const(a3)) =
                (&f.args[0], &f.args[1], &f.args[2])
            && matches!(
                a1.consttype,
                types::typoid::TIMESTAMP | types::typoid::TIMESTAMPTZ
            )
        {
            // matches timestamp.c generate_series_timestamp_support
            let (Some(s), Some(e), Some(st)) = (&a1.value, &a2.value, &a3.value) else {
                return clamp_row_est(0.0);
            };
            let (s, e) = (s.as_i64(), e.as_i64());
            let st = types::datetime::Interval::from_bytes(st.as_bytes());
            let dstep =
                (st.month as f64 * 30.0 + st.day as f64) * 86_400_000_000.0 + st.time as f64;
            if s != i64::MIN
                && s != i64::MAX
                && e != i64::MIN
                && e != i64::MAX
                && dstep != 0.0
                && let Some(d) = e.checked_sub(s)
            {
                return clamp_row_est((d as f64 / dstep + 1.0).floor());
            }
        }
        if p.proname == "generate_series"
            && matches!(f.args.len(), 2 | 3)
            && f.args
                .iter()
                .all(|a| matches!(a, Expr::Const(c) if c.consttype == types::typoid::NUMERIC))
        {
            // matches numeric.c generate_series_numeric_support
            // (ponytail: f64 arithmetic instead of NumericVar, differs only past 2^53)
            let vals: Vec<Option<f64>> = f
                .args
                .iter()
                .map(|a| match a {
                    Expr::Const(c) => c
                        .value
                        .as_ref()
                        .map(|d| types::numeric_float8_no_overflow(d.as_bytes())),
                    _ => None,
                })
                .collect();
            if vals.iter().any(|v| v.is_none()) {
                return clamp_row_est(0.0);
            }
            let v: Vec<f64> = vals.into_iter().flatten().collect();
            if v.iter().any(|x| !x.is_finite()) {
                return p.prorows as f64;
            }
            let step = v.get(2).copied().unwrap_or(1.0);
            if step != 0.0 {
                let d = v[1] - v[0];
                if (step < 0.0) != (d < 0.0) {
                    return clamp_row_est(0.0);
                }
                return clamp_row_est((d / step).trunc() + 1.0);
            }
        }
        if p.proname == "generate_series" {
            let ints: Option<Vec<f64>> = f
                .args
                .iter()
                .map(|a| match a {
                    Expr::Const(Const {
                        value: Some(d),
                        consttype: types::typoid::INT4,
                        ..
                    }) => Some(d.as_i32() as f64),
                    Expr::Const(Const {
                        value: Some(d),
                        consttype: types::typoid::INT8,
                        ..
                    }) => Some(d.as_i64() as f64),
                    _ => None,
                })
                .collect();
            if let Some(v) = ints
                && (v.len() == 2 || v.len() == 3)
            {
                let step = v.get(2).copied().unwrap_or(1.0);
                if step != 0.0 {
                    return clamp_row_est(((v[1] - v[0]) / step).floor() + 1.0);
                }
            }
        }
        p.prorows as f64
    }
}
