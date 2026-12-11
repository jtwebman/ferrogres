//! Running a compiled function (pl_exec.c): datum values, expressions
//! through [`query::spi`], every statement type, exception blocks, and
//! the error CONTEXT lines (`plpgsql_exec_error_callback`, SPI's
//! `_SPI_error_callback`).
//!
//! Context lines: SPI adds its line (`SQL statement "..."`, or an error
//! position becomes an internal one) where a statement runs; this frame's
//! line (`PL/pgSQL function f() line N at STMT`) is added once, when an
//! error first reaches an exception block or leaves the function, from
//! the statement that was running (`err_stmt` is not reset on errors).
//! Notices get the same lines as they pass each level.

use crate::gram::{BOOL, Compiler, INT4, RECORD, REFCURSOR, TEXT, valid_sqlstate};
use crate::host::{self, Res, Row};
use crate::nodes::{self, *};
use crate::{VOID, add_context, with_state};
use catalog::CatalogSnapshot;
use errors::{Arg, Msg, PgError, Result, Severity, SqlState, args, error, sqlstate};
use ext::Datum;
use parser::RawParseMode;
use parser::ast::{self, ColumnField};
use query::analyze::{Cx, ParamHooks};
use query::exec::expr::ExprState;
use query::nodes as qn;
use query::spi::{Spi, SpiColumn, SpiKind, SpiPlan, TriggerCall};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use types::Oid;

const UNKNOWN: Oid = 705;

/// A prepared expression (`expr->plan`).
pub struct CachedPlan {
    pub plan: SpiPlan,
    /// The latest catalogs it was found still good with.
    pub valid_for: RefCell<Arc<CatalogSnapshot>>,
    pub simple: bool,
    /// The datums it reads, with the types they had when it was planned.
    pub params: Vec<(Dno, Oid)>,
    /// The transition tables it was planned against.
    pub enrs: Vec<EnrCols>,
}

/// A transition table visible to a trigger function: its name and
/// (column name, type, typmod) list.
pub type EnrCols = (String, Vec<(String, Oid, i32)>);

/// A record value: its columns and, unless NULL, its fields.
#[derive(Clone, Debug)]
pub struct RecVal {
    pub typid: Oid,
    pub cols: Rc<Vec<SpiColumn>>,
    pub values: Option<Row>,
    /// A named row type's descriptor as of when the variable got its
    /// first value (the expanded record's `er_tupdesc`): its values are
    /// formed with it, so a later ALTER of the type shows on reading.
    pub desc: Option<Rc<catalog::record::RowDesc>>,
}

/// A datum's run-time value.
#[derive(Clone, Debug)]
pub enum Val {
    Scalar {
        value: Option<Datum>,
        typ: Oid,
        typmod: i32,
        coll: Oid,
    },
    /// `None`: a RECORD not yet assigned.
    Rec(Option<RecVal>),
    None,
}

/// What a statement returns to its caller (`PLPGSQL_RC_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rc_ {
    Ok,
    Exit,
    Return,
    Continue,
}

struct Estate<'f, 'a> {
    func: &'f Function,
    spi: Spi<'a>,
    cat: Arc<CatalogSnapshot>,
    vals: Vec<Val>,
    retval: Option<Datum>,
    rettype: Oid,
    /// RETURN of a row (composite results).
    rettuple: Option<Row>,
    /// Its columns (checked against a trigger's table).
    rettuple_cols: Option<Vec<SpiColumn>>,
    /// Columns of a RETURN expression's row, whose types must match the
    /// result type's at function end.
    ret_expr_cols: Option<Vec<SpiColumn>>,
    /// A RETURN expression's composite value, deformed into `rettuple`
    /// once the function is done (`estate->retval`).
    /// With whether it is a record variable's (an expanded record).
    ret_datum: Option<(Datum, bool)>,
    tuple_rows: Vec<Row>,
    /// The result row type of a set or composite result.
    result_cols: Option<Vec<(Oid, i32)>>,
    err_stmt: Option<&'f Stmt>,
    err_text: Option<&'static str>,
    err_var_lineno: Option<i32>,
    /// The error being handled (GET STACKED DIAGNOSTICS, RAISE;).
    cur_error: Option<PgError>,
    eval_processed: u64,
    exitlabel: Option<String>,
    /// The error passing through now already has this frame's line.
    annotated: bool,
    casts: HashMap<(Oid, Oid, i32), Option<Rc<ExprState>>>,
    /// Cursor variables OPEN gave a generated portal name.
    unnamed_bound: Vec<Dno>,
    /// `plpgsql.extra_warnings` / `plpgsql.extra_errors` at call time.
    opts: crate::comp::Options,
    /// The USING values of the last EXECUTE (`format_preparedparamsdata`).
    dyn_params: Vec<(Option<Datum>, Oid)>,
    /// `estate->atomic`: false only for a top-level CALL or DO (and what
    /// they call), which may COMMIT and ROLLBACK.
    atomic: bool,
    /// The error being passed up gets no SQL statement context line.
    skip_spi_ctx: bool,
    /// The EXECUTE running is a FOR loop's (SPI_cursor_parse_open): only
    /// its parse errors get SPI's context, not those of starting it.
    dyn_cursor: bool,
    /// The error that ends the cursor loop running now, once the rows
    /// fetched before it are done; a COMMIT or ROLLBACK in the loop body
    /// runs the cursor to its end, so it raises the error.
    pending_err: Option<PgError>,
    /// How many FOR loops over a DML statement's RETURNING rows run.
    dml_loops: u32,
    /// `SPI_register_trigger_data`: the trigger's transition tables.
    enrs: Vec<EnrCols>,
}

impl<'f, 'a> Estate<'f, 'a> {
    fn new(func: &'f Function, spi: Spi<'a>) -> Result<Self> {
        let cat = spi.catalog()?;
        let opts = crate::comp::Options::from_guc(spi.env.guc);
        let atomic = !spi.nonatomic.get();
        Ok(Estate {
            func,
            spi,
            cat,
            vals: Vec::new(),
            retval: None,
            rettype: 0,
            rettuple: None,
            rettuple_cols: None,
            ret_expr_cols: None,
            ret_datum: None,
            tuple_rows: Vec::new(),
            result_cols: None,
            err_stmt: None,
            err_text: None,
            err_var_lineno: None,
            cur_error: None,
            eval_processed: 0,
            exitlabel: None,
            annotated: false,
            casts: HashMap::new(),
            unnamed_bound: Vec::new(),
            opts,
            dyn_params: Vec::new(),
            atomic,
            skip_spi_ctx: false,
            dyn_cursor: false,
            pending_err: None,
            dml_loops: 0,
            enrs: Vec::new(),
        })
    }
}

/// `plpgsql_exec_function` (and the inline handler's run): the result
/// rows and whether they are whole rows.
pub fn exec_function(func: &Function, spi: Spi, args: Row, set: bool) -> Result<(Vec<Row>, bool)> {
    let mut es = Estate::new(func, spi)?;
    let r = es.run(args, set);
    r.map_err(|e| es.annotate(e))
}

/// `plpgsql_exec_trigger`: the row to use instead of the one the
/// trigger fired for (`None`: NULL, skip it).
pub fn exec_trigger(func: &Function, spi: Spi, t: &TriggerCall) -> Result<Option<Row>> {
    let mut es = Estate::new(func, spi)?;
    let r = es.run_trigger(t);
    r.map_err(|e| es.annotate(e))
}

/// `plpgsql_exec_event_trigger`.
pub fn exec_event_trigger(func: &Function, spi: Spi, event: &str, tag: &str) -> Result<()> {
    let mut es = Estate::new(func, spi)?;
    let r = es.run_event_trigger(event, tag);
    r.map_err(|e| es.annotate(e))
}

/// `exception_matches_conditions`.
fn matches_conditions(code: SqlState, conds: &[Condition]) -> bool {
    conds.iter().any(|c| match c {
        Condition::Others => code != sqlstate::QUERY_CANCELED && code != sqlstate::ASSERT_FAILURE,
        Condition::State(s) if &s[2..] == b"000" => code.0[..2] == s[..2],
        Condition::State(s) => code.0 == *s,
    })
}

fn text_datum(s: &str) -> Datum {
    Datum::from_bytes(types::textin(s))
}

fn spi_context(mode: RawParseMode, query: &str) -> Msg {
    let id = match mode {
        RawParseMode::PlpgsqlExpr => "PL/pgSQL expression \"%s\"",
        RawParseMode::PlpgsqlAssign1
        | RawParseMode::PlpgsqlAssign2
        | RawParseMode::PlpgsqlAssign3 => "PL/pgSQL assignment \"%s\"",
        _ => "SQL statement \"%s\"",
    };
    Msg {
        id,
        args: vec![Arg::from(query)],
    }
}

/// `_SPI_error_callback`.
fn spi_error(mut e: PgError, mode: RawParseMode, query: &str) -> PgError {
    if let Some(p) = e.position.filter(|&p| p > 0) {
        e.position = None;
        e.internal_position = Some(p);
        e.internal_query = Some(query.to_string());
        e
    } else {
        add_context(e, spi_context(mode, query))
    }
}

impl<'f, 'a> Estate<'f, 'a> {
    // ---- context ----

    /// `plpgsql_exec_error_callback`'s line.
    fn context_line(&self) -> Msg {
        let sig = Arg::from(&self.func.fn_signature);
        let lineno = self
            .err_var_lineno
            .or(self.err_stmt.map(|s| s.lineno))
            .unwrap_or(0);
        if let Some(t) = self.err_text {
            if lineno > 0 {
                return Msg {
                    id: "PL/pgSQL function %s line %d %s",
                    args: vec![sig, Arg::from(lineno), Arg::Msg(Msg::new(t))],
                };
            }
            return Msg {
                id: "PL/pgSQL function %s %s",
                args: vec![sig, Arg::Msg(Msg::new(t))],
            };
        }
        if let Some(s) = self.err_stmt
            && lineno > 0
        {
            return Msg {
                id: "PL/pgSQL function %s line %d at %s",
                args: vec![sig, Arg::from(lineno), Arg::Msg(Msg::new(s.typename()))],
            };
        }
        Msg {
            id: "PL/pgSQL function %s",
            args: vec![sig],
        }
    }

    /// Give a passing error this frame's line, once.
    fn annotate(&mut self, e: PgError) -> PgError {
        if self.annotated {
            return e;
        }
        self.annotated = true;
        add_context(e, self.context_line())
    }

    /// Run `f` as an SPI call for `query`: errors get SPI's context (only
    /// SPI's: this frame adds its own line later), notices both.
    fn spi_call<R>(
        &mut self,
        mode: RawParseMode,
        query: &str,
        spi_ctx: bool,
        f: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let mark = self.spi.session().notices.borrow().len();
        let line = self.context_line();
        // The error context stack callers below see (GET DIAGNOSTICS
        // PG_CONTEXT): this frame's line, under SPI's when it has one.
        let frame = if spi_ctx {
            Msg {
                id: "%s\n%s",
                args: vec![Arg::Msg(spi_context(mode, query)), Arg::Msg(line.clone())],
            }
        } else {
            line.clone()
        };
        with_state(self.spi.session(), |st| st.ctx_stack.push(frame));
        let r = f(self);
        with_state(self.spi.session(), |st| st.ctx_stack.pop());
        let mut n = self.spi.session().notices.borrow_mut();
        for x in n.iter_mut().skip(mark) {
            let mut e = std::mem::replace(
                x,
                PgError::new(
                    Severity::Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "",
                    vec![],
                ),
            );
            if spi_ctx {
                e = add_context(e, spi_context(mode, query));
            }
            *x = add_context(e, line.clone());
        }
        drop(n);
        if let Ok(c) = self.spi.catalog() {
            self.cat = c;
        }
        let skip = std::mem::take(&mut self.skip_spi_ctx);
        r.map_err(|e| {
            if spi_ctx && !skip {
                spi_error(e, mode, query)
            } else {
                e
            }
        })
    }

    /// The level an extra check `bit` reports at: ERROR, WARNING or off.
    fn xcheck(&self, bit: u8) -> Option<Severity> {
        if self.opts.extra_errors & bit != 0 {
            Some(Severity::Error)
        } else if self.opts.extra_warnings & bit != 0 {
            Some(Severity::Warning)
        } else {
            None
        }
    }

    /// Report `e` at its severity: an error, or a notice with this
    /// frame's line.
    fn report(&mut self, e: PgError) -> Result<()> {
        if e.severity >= Severity::Error {
            return Err(e);
        }
        let e = add_context(e, self.context_line());
        self.spi.notice(e);
        Ok(())
    }

    /// strict_multi_assignment: source and target field counts differ.
    // matches src/pl/plpgsql/src/pl_exec.c exec_move_row_from_fields
    fn check_multi_assign(&mut self, nsrc: usize, ntarget: usize) -> Result<()> {
        let Some(level) = self.xcheck(crate::comp::XCHECK_STRICTMULTIASSIGNMENT) else {
            return Ok(());
        };
        if nsrc == ntarget {
            return Ok(());
        }
        let which = if level == Severity::Error {
            "extra_errors"
        } else {
            "extra_warnings"
        };
        let e = PgError::new(
            level,
            sqlstate::DATATYPE_MISMATCH,
            "number of source and target fields in assignment does not match",
            vec![],
        )
        .detail(
            "%s check of %s is active.",
            args!["strict_multi_assignment", which],
        )
        .hint(
            "Make sure the query returns the exact list of columns.",
            vec![],
        );
        self.report(e)
    }

    // ---- setup ----

    /// `copy_plpgsql_datums`.
    fn init_datums(&mut self) {
        let func = self.func;
        let cat = self.cat.clone();
        for d in &func.datums {
            let v = match d {
                nodes::Datum::Var(v) => Val::Scalar {
                    value: None,
                    typ: v.datatype.typoid,
                    typmod: v.datatype.atttypmod,
                    coll: v.datatype.collation,
                },
                nodes::Datum::Rec(r) => Val::Rec(self.empty_rec(&cat, r.rectypeid)),
                _ => Val::None,
            };
            self.vals.push(v);
        }
    }

    fn run(&mut self, args: Row, set: bool) -> Result<(Vec<Row>, bool)> {
        let func = self.func;
        self.err_text = Some("during initialization of execution state");
        self.init_datums();
        self.result_cols = result_columns(&self.cat.clone(), func);
        self.err_text = Some("while storing call arguments into local variables");
        for (i, &dno) in func.fn_argvarnos.iter().enumerate() {
            let v = args.get(i).cloned().flatten();
            match &mut self.vals[dno] {
                Val::Scalar { value, .. } => *value = v,
                Val::Rec(r) => {
                    if let Some(d) = v {
                        let (cols, row) = self.datum_row(&d)?;
                        self.move_row(dno, &cols, Some(&row))?;
                    } else if let Some(r) = r {
                        r.values = None;
                    }
                }
                Val::None => {}
            }
        }
        self.err_text = Some("during function entry");
        self.set_found(false);
        self.err_text = None;
        let rc = self.exec_toplevel_block()?;
        if rc != Rc_::Return {
            self.err_text = None;
            self.err_stmt = None;
            return Err(error!(
                sqlstate::S_R_E_FUNCTION_EXECUTED_NO_RETURN_STATEMENT,
                "control reached end of function without RETURN"
            ));
        }
        self.err_text = Some("while casting return value to function's return type");
        self.finish_ret_datum(false)?;
        if let Some(cols) = self.ret_expr_cols.take() {
            self.check_row_types(&cols)?;
        }
        if func.fn_retset {
            let _ = set;
            let tuple = func.fn_retistuple;
            return Ok((std::mem::take(&mut self.tuple_rows), tuple));
        }
        if func.fn_retistuple && self.result_cols.is_none() {
            // RECORD with no declared columns: the value carries its own.
            let cols = self.rettuple_cols.take().unwrap_or_default();
            let v = match self.rettuple.take() {
                Some(row) => self.form_record(&RecVal {
                    typid: RECORD,
                    cols: Rc::new(cols),
                    values: Some(row),
                    desc: None,
                })?,
                None => None,
            };
            return Ok((vec![vec![v]], false));
        }
        if func.fn_retistuple {
            let n = self.result_cols.as_ref().map_or(0, Vec::len);
            let row = self.rettuple.take().unwrap_or_else(|| vec![None; n]);
            return Ok((vec![row], true));
        }
        let v = match self.retval.take() {
            Some(v) if func.fn_rettype != VOID => {
                let (rt, rm) = (self.rettype, -1);
                self.cast(Some(v), rt, rm, func.fn_rettype, -1)?
            }
            // exec_stmt_return: a VOID function returns a non-null void, a procedure NULL
            _ if func.fn_rettype == VOID && func.fn_prokind != b'p' => Some(Datum::from_word(0)),
            _ => None,
        };
        self.err_text = Some("during function exit");
        Ok((vec![vec![v]], false))
    }

    fn run_event_trigger(&mut self, event: &str, tag: &str) -> Result<()> {
        self.err_text = Some("during initialization of execution state");
        self.init_datums();
        for (&dno, s) in self.func.trig_varnos.iter().zip([event, tag]) {
            if let Val::Scalar { value, .. } = &mut self.vals[dno] {
                *value = Some(text_datum(s));
            }
        }
        self.err_text = Some("during function entry");
        self.set_found(false);
        self.err_text = None;
        if self.exec_toplevel_block()? != Rc_::Return {
            self.err_text = None;
            self.err_stmt = None;
            return Err(error!(
                sqlstate::S_R_E_FUNCTION_EXECUTED_NO_RETURN_STATEMENT,
                "control reached end of trigger procedure without RETURN"
            ));
        }
        self.err_text = Some("during function exit");
        Ok(())
    }

    fn run_trigger(&mut self, t: &TriggerCall) -> Result<Option<Row>> {
        const ROW: i16 = 1;
        let func = self.func;
        self.err_text = Some("during initialization of execution state");
        self.init_datums();
        let ev = t.event;
        let row_level = ev & ROW != 0;
        for n in [&t.trigger.tgoldtable, &t.trigger.tgnewtable]
            .into_iter()
            .flatten()
        {
            let cols = t.cols.iter().map(|c| (c.name.clone(), c.typ, c.typmod));
            self.enrs.push((n.clone(), cols.collect()));
        }
        let cols = Rc::new(t.cols.to_vec());
        let rec = |values: Option<Row>| {
            Val::Rec(Some(RecVal {
                typid: t.rel.reltype,
                cols: cols.clone(),
                values: values.filter(|_| row_level),
                desc: None,
            }))
        };
        let v = &func.trig_varnos;
        self.vals[v[0]] = rec(t.new.as_deref().map(host::from_host_row));
        self.vals[v[1]] = rec(t.old.as_deref().map(host::from_host_row));
        let name = |s: &str| Some(Datum::from_bytes(types::namein(s)));
        let txt = |s: &str| Some(text_datum(s));
        let nsp = (self.cat.namespace(t.rel.relnamespace))
            .map_or("", |n| n.nspname.as_str())
            .to_string();
        let argv = (!t.args.is_empty()).then(|| host::text_array(t.args));
        let values = [
            name(&t.trigger.tgname),
            txt(match ev & (2 | 64) {
                2 => "BEFORE",
                64 => "INSTEAD OF",
                _ => "AFTER",
            }),
            txt(if row_level { "ROW" } else { "STATEMENT" }),
            txt(match ev & (4 | 8 | 16 | 32) {
                4 => "INSERT",
                8 => "DELETE",
                16 => "UPDATE",
                _ => "TRUNCATE",
            }),
            Some(Datum::from_oid(t.rel.oid)),
            name(&t.rel.relname),
            name(&t.rel.relname),
            name(&nsp),
            Some(Datum::from_i32(t.args.len() as i32)),
            argv,
        ];
        for (&dno, val) in v[2..].iter().zip(values) {
            if let Val::Scalar { value, .. } = &mut self.vals[dno] {
                *value = val;
            }
        }
        self.err_text = Some("during function entry");
        self.set_found(false);
        self.err_text = None;
        let rc = self.exec_toplevel_block()?;
        if rc != Rc_::Return {
            self.err_text = None;
            self.err_stmt = None;
            return Err(error!(
                sqlstate::S_R_E_FUNCTION_EXECUTED_NO_RETURN_STATEMENT,
                "control reached end of trigger procedure without RETURN"
            ));
        }
        self.err_text = Some("during function exit");
        if func.fn_retset {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "trigger procedure cannot return a set"
            ));
        }
        self.finish_ret_datum(true)?;
        let (Some(row), true) = (self.rettuple.take(), row_level) else {
            return Ok(None);
        };
        // convert_tuples_by_position
        let got = self.rettuple_cols.take().unwrap_or_default();
        let msg = "returned row structure does not match the structure of the triggering table";
        for (i, want) in t.cols.iter().enumerate() {
            let Some(g) = got.get(i) else { break };
            if g.typ != want.typ || (g.typmod != want.typmod && want.typmod >= 0) {
                let cx = Cx {
                    cat: &self.cat,
                    sp: self.spi.sp(),
                    dt: self.spi.dt,
                    sql: "",
                    params: None,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                return Err(error!(sqlstate::DATATYPE_MISMATCH, "%s", msg).detail(
                    "Returned type %s does not match expected type %s in column \"%s\" (position %d).",
                    args![
                        query::analyze::format_type_with_typemod(&cx, g.typ, g.typmod),
                        query::analyze::format_type_with_typemod(&cx, want.typ, want.typmod),
                        want.name.as_str(),
                        i as i32 + 1
                    ],
                ));
            }
        }
        if got.len() != t.cols.len() {
            return Err(error!(sqlstate::DATATYPE_MISMATCH, "%s", msg).detail(
                "Number of returned columns (%d) does not match expected column count (%d).",
                args![got.len() as i32, t.cols.len() as i32],
            ));
        }
        Ok(Some(row))
    }

    /// The RETURN expression's composite value as the result row
    /// (`deconstruct_composite_datum` after the function body). A record
    /// variable's tuple returned as it is (by a trigger, or as the
    /// function's own type) is read by the caller in stock: its errors get
    /// no line from this function.
    fn finish_ret_datum(&mut self, trigger: bool) -> Result<()> {
        let Some((d, er)) = self.ret_datum.take() else {
            return Ok(());
        };
        let callers = er
            && (trigger
                || catalog::record::type_of(&host::to_host(&d)) == Some(self.func.fn_rettype));
        let (cols, row) = match self.datum_row(&d) {
            Err(e) if callers => {
                self.annotated = true;
                return Err(e);
            }
            r => r?,
        };
        self.ret_expr_cols = Some(cols.clone());
        self.rettuple = Some(self.coerce_row(&cols, row)?);
        self.rettuple_cols = Some(cols);
        Ok(())
    }

    /// A record of type `typid`: NULL with that row type, or unassigned
    /// for RECORD.
    fn empty_rec(&self, cat: &CatalogSnapshot, typid: Oid) -> Option<RecVal> {
        if typid == RECORD {
            return None;
        }
        let relid = cat.typ(cat.base_type(typid)).map_or(0, |t| t.typrelid);
        let cols = cat
            .columns(relid)
            .iter()
            .filter(|a| !a.attisdropped)
            .map(|a| SpiColumn {
                name: a.attname.clone(),
                typ: a.atttypid,
                typmod: a.atttypmod,
            })
            .collect();
        Some(RecVal {
            typid,
            cols: Rc::new(cols),
            values: None,
            desc: None,
        })
    }

    fn set_found(&mut self, b: bool) {
        let d = self.func.found_varno;
        if let Val::Scalar { value, .. } = &mut self.vals[d] {
            *value = Some(Datum::from_bool(b));
        }
    }

    fn exec_toplevel_block(&mut self) -> Result<Rc_> {
        // err_stmt is the block itself while it runs (exec_toplevel_block).
        let block = &self.func.action;
        let rc = self.exec_block(block, self.func.action_lineno)?;
        self.err_stmt = None;
        Ok(rc)
    }

    // ---- values ----

    /// `exec_cast_value`.
    fn cast(
        &mut self,
        v: Option<Datum>,
        from: Oid,
        fromtypmod: i32,
        to: Oid,
        totypmod: i32,
    ) -> Result<Option<Datum>> {
        if from == to && (fromtypmod == totypmod || totypmod == -1) {
            return Ok(v);
        }
        // a NULL still meets a domain's NOT NULL
        if v.is_none() && self.cat.typ(to).is_none_or(|t| t.typtype != b'd') {
            return Ok(None);
        }
        let key = (from, to, totypmod);
        let e = match self.casts.get(&key) {
            Some(e) => e.clone(),
            None => {
                let e = self
                    .spi
                    .compile_cast(&self.cat, from, to, totypmod)?
                    .map(Rc::new);
                self.casts.insert(key, e.clone());
                e
            }
        };
        match e {
            None => Ok(v),
            Some(e) => self
                .spi
                .eval(&self.cat, &e, vec![host::to_host_opt(&v)])
                .map(|r| host::from_host_opt(&r)),
        }
    }

    /// `Spi::cursor_fetch` with plpgsql's values.
    fn fetch(
        &self,
        name: &str,
        dir: ast::FetchDirection,
        count: i64,
        is_move: bool,
    ) -> Result<(Vec<SpiColumn>, Vec<Row>, u64)> {
        let (c, rows, n) = self.spi.cursor_fetch(name, dir, count, is_move)?;
        Ok((c, rows.iter().map(|r| host::from_host_row(r)).collect(), n))
    }

    /// `convert_value_to_string`.
    fn to_text(&self, v: &Datum, typ: Oid) -> Result<String> {
        self.spi.output(&self.cat, typ, &host::to_host(v))
    }

    /// `plpgsql_exec_get_datum_type_info`: type, typmod, collation.
    fn datum_type_info(&self, dno: Dno) -> Result<(Oid, i32, Oid)> {
        match (&self.func.datums[dno], &self.vals[dno]) {
            (
                _,
                Val::Scalar {
                    typ, typmod, coll, ..
                },
            ) => Ok((*typ, *typmod, *coll)),
            (nodes::Datum::Rec(r), Val::Rec(v)) => {
                Ok((v.as_ref().map_or(r.rectypeid, |v| v.typid), -1, 0))
            }
            (nodes::Datum::RecField(f), _) => {
                let (_, c) = self.recfield(f)?;
                // ponytail: the type's collation, not the column's attcollation
                // (SpiColumn has none); add it when a record carries collations
                let coll = self.cat.typ(c.typ).map_or(0, |t| t.typcollation);
                Ok((c.typ, c.typmod, coll))
            }
            _ => Ok((RECORD, -1, 0)),
        }
    }

    /// The record of field `f` and the field's column.
    fn recfield(&self, f: &RecField) -> Result<(usize, SpiColumn)> {
        let parent = self.func.datums[f.recparentno].refname();
        let Val::Rec(Some(r)) = &self.vals[f.recparentno] else {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "record \"%s\" is not assigned yet", parent
            )
            .detail(
                "The tuple structure of a not-yet-assigned record is indeterminate.",
                vec![],
            ));
        };
        match r.cols.iter().position(|c| c.name == f.fieldname) {
            Some(i) => Ok((i, r.cols[i].clone())),
            None => Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "record \"%s\" has no field \"%s\"", parent, &f.fieldname
            )),
        }
    }

    /// The value of datum `dno` as a query parameter (`exec_eval_datum`).
    fn datum_value(&self, dno: Dno) -> Result<Option<Datum>> {
        match (&self.func.datums[dno], &self.vals[dno]) {
            (_, Val::Scalar { value, .. }) => Ok(value.clone()),
            (nodes::Datum::RecField(f), _) => {
                let (i, _) = self.recfield(f)?;
                let Val::Rec(Some(r)) = &self.vals[f.recparentno] else {
                    unreachable!()
                };
                Ok(r.values.as_ref().and_then(|v| v[i].clone()))
            }
            (_, Val::Rec(None)) => Ok(None),
            (_, Val::Rec(Some(r))) if r.values.is_none() => Ok(None),
            (_, Val::Rec(Some(r))) => self.form_record(r),
            _ => Err(composite_not_supported()),
        }
    }

    /// A record's value as a composite datum (`expanded_record_get_tuple`).
    fn form_record(&self, r: &RecVal) -> Result<Option<Datum>> {
        use query::exec::record;
        let cat = &self.cat;
        let values = r.values.as_deref().unwrap_or_default();
        if let Some(d) = &r.desc {
            // expanded_record_get_tuple: formed with the record's own
            // descriptor and stamped with its version
            let mut it = values.iter();
            let vals: Row = (d.attrs.iter())
                .map(|a| match a.typid {
                    0 => None,
                    _ => it.next().cloned().flatten(),
                })
                .collect();
            return record::form(
                &d.stamp(cat.base_type(r.typid)),
                &d.attrs,
                &host::to_host_row(&vals),
            )
            .map(|d| Some(host::from_host(&d)));
        }
        if r.typid != RECORD && cat.typ(r.typid).is_some_and(|t| t.typrelid != 0) {
            let desc = record::named_desc(cat, r.typid)?;
            let mut it = values.iter();
            let vals: Row = (desc.iter())
                .map(|a| {
                    if a.typid == 0 {
                        None
                    } else {
                        it.next().cloned().flatten()
                    }
                })
                .collect();
            return record::form_as(cat, r.typid, &desc, &host::to_host_row(&vals))
                .map(|d| Some(host::from_host(&d)));
        }
        let desc: Vec<_> = (r.cols.iter())
            .map(|c| {
                let mut a = record::attr_of_type(cat, c.typ);
                a.name = c.name.clone();
                a
            })
            .collect();
        record::form_as(cat, RECORD, &desc, &host::to_host_row(values))
            .map(|d| Some(host::from_host(&d)))
    }

    /// `exec_assign_value`: store `v` (of type `typ`) into `target`.
    fn assign_value(&mut self, target: Dno, v: Option<Datum>, typ: Oid, typmod: i32) -> Result<()> {
        let func = self.func;
        match &func.datums[target] {
            nodes::Datum::Var(var) => {
                if var.notnull && v.is_none() {
                    return Err(error!(
                        sqlstate::NULL_VALUE_NOT_ALLOWED,
                        "null value cannot be assigned to variable \"%s\" declared NOT NULL",
                        &var.refname
                    ));
                }
                let (to, tomod) = match &self.vals[target] {
                    Val::Scalar { typ, typmod, .. } => (*typ, *typmod),
                    _ => (var.datatype.typoid, var.datatype.atttypmod),
                };
                let v = self.cast(v, typ, typmod, to, tomod)?;
                if let Val::Scalar { value, .. } = &mut self.vals[target] {
                    *value = v;
                }
                Ok(())
            }
            nodes::Datum::RecField(f) => {
                let (i, c) = self.recfield(f)?;
                let v = self.cast(v, typ, typmod, c.typ, c.typmod)?;
                // instantiate_empty_record_variable: the type as it is now
                let desc = match &self.vals[f.recparentno] {
                    Val::Rec(Some(r))
                        if r.desc.is_none()
                            && self
                                .cat
                                .typ(self.cat.base_type(r.typid))
                                .is_some_and(|t| t.typrelid != 0) =>
                    {
                        Some(Rc::new(catalog::record::row_desc(
                            &self.cat,
                            self.cat.base_type(r.typid),
                        )?))
                    }
                    _ => None,
                };
                if let Val::Rec(Some(r)) = &mut self.vals[f.recparentno] {
                    if desc.is_some() {
                        r.desc = desc;
                    }
                    let n = r.cols.len();
                    r.values.get_or_insert_with(|| vec![None; n])[i] = v;
                }
                Ok(())
            }
            nodes::Datum::Row(_) | nodes::Datum::Rec(_) => {
                if let Some(d) = &v {
                    let base = self.cat.base_type(typ);
                    if base != RECORD && self.cat.typ(base).is_none_or(|t| t.typtype != b'c') {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "cannot assign non-composite value to a record variable"
                        ));
                    }
                    if let nodes::Datum::Rec(r) = &func.datums[target]
                        && self.move_datum_to_er(target, r.rectypeid, d)?
                    {
                        return Ok(());
                    }
                    let (cols, row) = self.datum_row(d)?;
                    return self.move_row(target, &cols, Some(&row));
                }
                if let nodes::Datum::Rec(r) = &func.datums[target]
                    && r.notnull
                {
                    return Err(error!(
                        sqlstate::NULL_VALUE_NOT_ALLOWED,
                        "null value cannot be assigned to variable \"%s\" declared NOT NULL",
                        &r.refname
                    ));
                }
                self.move_row(target, &[], None)
            }
        }
    }

    /// `make_expanded_record_from_typeid` for named row type `typid` (or a
    /// domain over one): its current columns and descriptor, no value yet.
    fn new_er(&self, typid: Oid) -> Result<RecVal> {
        let desc = catalog::record::row_desc(&self.cat, self.cat.base_type(typid))?;
        let mut r = self.empty_rec(&self.cat, typid).unwrap();
        r.desc = Some(Rc::new(desc));
        Ok(r)
    }

    /// The type of the expanded record a variable declared `rectypeid`
    /// holds for a value of named row type `t` (`er_decltypeid`), if it
    /// takes one as it is.
    fn er_type(&self, rectypeid: Oid, t: Oid) -> Option<Oid> {
        if rectypeid == RECORD {
            Some(t)
        } else {
            (self.cat.base_type(rectypeid) == t).then_some(rectypeid)
        }
    }

    /// `target`'s expanded record if it is one of type `typid`, else a new
    /// one (`rec->erh`, or `make_expanded_record_for_rec`).
    fn er_for(&self, target: Dno, typid: Oid) -> Result<RecVal> {
        match &self.vals[target] {
            Val::Rec(Some(r)) if r.typid == typid && r.desc.is_some() => Ok(r.clone()),
            _ => self.new_er(typid),
        }
    }

    /// exec_move_row_from_datum for a datum of a named row type stored in
    /// a record variable of that type or of `record`: into the variable's
    /// expanded record, or a new one, deformed with that record's
    /// descriptor (`expanded_record_set_tuple`'s `heap_datum_check`).
    /// False if the datum isn't such a case.
    fn move_datum_to_er(&mut self, target: Dno, rectypeid: Oid, d: &Datum) -> Result<bool> {
        let Some(t) = catalog::record::type_of(&host::to_host(d)) else {
            return Ok(false);
        };
        let named = self.cat.typ(t).is_some_and(|x| x.typrelid != 0);
        let Some(et) = self.er_type(rectypeid, t).filter(|_| named) else {
            return Ok(false);
        };
        let mut er = self.er_for(target, et)?;
        let desc = er.desc.clone().unwrap();
        let rec = catalog::record::deform_with(&host::to_host(d), &|_, _| Ok((*desc).clone()))?;
        let vals = rec.desc.iter().zip(rec.vals);
        er.values = Some(
            vals.filter(|(a, _)| a.typid != 0)
                .map(|(_, v)| host::from_host_opt(&v))
                .collect(),
        );
        self.vals[target] = Val::Rec(Some(er));
        Ok(true)
    }

    /// exec_move_row_from_datum of record variable `src`'s expanded record
    /// into record variable `target` of the same named type:
    /// `check_record_tupdescs_match` of their descriptors. False if not
    /// such a case.
    fn move_er_to_er(&mut self, target: Dno, rectypeid: Oid, src: Dno) -> Result<bool> {
        let Val::Rec(Some(s)) = &self.vals[src] else {
            return Ok(false);
        };
        let (Some(sd), Some(vals)) = (s.desc.clone(), s.values.clone()) else {
            return Ok(false);
        };
        let Some(et) = self.er_type(rectypeid, self.cat.base_type(s.typid)) else {
            return Ok(false);
        };
        let mut er = self.er_for(target, et)?;
        let dd = er.desc.clone().unwrap();
        if !sd.same_version(&dd) && !sd.compatible_with(&dd) {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "assigned value is incompatible with the variable's type"
            )
            .detail(
                "A variable can retain the type definition established when it was first used.",
                vec![],
            ));
        }
        er.values = Some(vals);
        self.vals[target] = Val::Rec(Some(er));
        Ok(true)
    }

    /// A composite value's columns and fields (`expanded_record_...` /
    /// `heap_deform_tuple` of a `HeapTupleHeader` result).
    fn datum_row(&self, d: &Datum) -> Result<(Vec<SpiColumn>, Row)> {
        let rec = query::exec::record::deform(&self.cat, &host::to_host(d))?;
        // a named row type's descriptor carries its columns' typmods
        let relid = self.cat.typ(rec.typid).map_or(0, |t| t.typrelid);
        let atts = self.cat.columns(relid);
        let mut cols = Vec::new();
        let mut row = Vec::new();
        for (i, (a, v)) in rec.desc.iter().zip(rec.vals).enumerate() {
            if a.typid == 0 {
                continue;
            }
            let typmod = (atts.get(i))
                .filter(|c| c.atttypid == a.typid)
                .map_or(-1, |c| c.atttypmod);
            cols.push(SpiColumn {
                name: a.name.clone(),
                typ: a.typid,
                typmod,
            });
            row.push(host::from_host_opt(&v));
        }
        Ok((cols, row))
    }

    /// `exec_move_row`: assign a row (columns `cols`, or none: all NULL)
    /// to a record or row variable.
    fn move_row(&mut self, target: Dno, cols: &[SpiColumn], row: Option<&Row>) -> Result<()> {
        let func = self.func;
        match &func.datums[target] {
            nodes::Datum::Row(r) => {
                if !cols.is_empty() {
                    self.check_multi_assign(cols.len(), r.varnos.len())?;
                }
                for (i, &v) in r.varnos.iter().enumerate() {
                    let (val, t, m) = match (row, cols.get(i)) {
                        (Some(row), Some(c)) => (row.get(i).cloned().flatten(), c.typ, c.typmod),
                        _ => (None, UNKNOWN, -1),
                    };
                    self.assign_value(v, val, t, m)?;
                }
                Ok(())
            }
            nodes::Datum::Rec(rec) => {
                if rec.rectypeid == RECORD {
                    self.vals[target] = Val::Rec(if row.is_none() && cols.is_empty() {
                        match &self.vals[target] {
                            Val::Rec(Some(old)) => Some(RecVal {
                                values: None,
                                ..old.clone()
                            }),
                            _ => None,
                        }
                    } else {
                        Some(RecVal {
                            typid: RECORD,
                            cols: Rc::new(cols.to_vec()),
                            values: row.cloned(),
                            desc: None,
                        })
                    });
                    return Ok(());
                }
                let named = self
                    .cat
                    .typ(self.cat.base_type(rec.rectypeid))
                    .is_some_and(|t| t.typrelid != 0);
                let mut rv = match &self.vals[target] {
                    Val::Rec(Some(r)) if r.desc.is_some() || row.is_none() || !named => r.clone(),
                    // make_expanded_record_for_rec: the type as it is now
                    _ if row.is_some() && named => self.new_er(rec.rectypeid)?,
                    _ => self.empty_rec(&self.cat.clone(), rec.rectypeid).unwrap(),
                };
                if !cols.is_empty() {
                    self.check_multi_assign(cols.len(), rv.cols.len())?;
                }
                rv.values = match row {
                    None => None,
                    Some(row) => {
                        let mut out = Vec::with_capacity(rv.cols.len());
                        for (i, c) in rv.cols.clone().iter().enumerate() {
                            let (v, t, m) = match cols.get(i) {
                                Some(sc) => (row.get(i).cloned().flatten(), sc.typ, sc.typmod),
                                None => (None, UNKNOWN, -1),
                            };
                            out.push(self.cast(v, t, m, c.typ, c.typmod)?);
                        }
                        Some(out)
                    }
                };
                self.vals[target] = Val::Rec(Some(rv));
                Ok(())
            }
            _ => Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unsupported target type: %d", 0
            )),
        }
    }

    /// Fields of a record or row variable as a row (`make_tuple_from_row`).
    fn row_of(&self, dno: Dno) -> Result<(Vec<SpiColumn>, Option<Row>)> {
        match (&self.func.datums[dno], &self.vals[dno]) {
            (nodes::Datum::Row(r), _) => {
                let mut cols = Vec::new();
                let mut vals = Vec::new();
                for (i, &v) in r.varnos.iter().enumerate() {
                    let (t, m, _) = self.datum_type_info(v)?;
                    cols.push(SpiColumn {
                        name: r.fieldnames[i].clone(),
                        typ: t,
                        typmod: m,
                    });
                    vals.push(self.datum_value(v)?);
                }
                Ok((cols, Some(vals)))
            }
            (nodes::Datum::Rec(r), Val::Rec(None)) => Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "record \"%s\" is not assigned yet", &r.refname
            )
            .detail(
                "The tuple structure of a not-yet-assigned record is indeterminate.",
                vec![],
            )),
            (_, Val::Rec(Some(r))) => Ok(((*r.cols).clone(), r.values.clone())),
            _ => Err(composite_not_supported()),
        }
    }

    // ---- expressions ----

    /// `exec_prepare_plan`: the expression's plan, (re)made if there is
    /// none, the catalogs changed or a parameter's type did.
    fn plan(&mut self, id: ExprId) -> Result<Rc<CachedPlan>> {
        let e = &self.func.exprs[id];
        let cached = e.plan.borrow().clone();
        if let Some(p) = cached
            && p.enrs == self.enrs
            && p.params
                .iter()
                .all(|&(d, t)| self.datum_type_info(d).map(|x| x.0).unwrap_or(0) == t)
        {
            // (locks its relations: DDL committed while waiting replans)
            let then = p.valid_for.borrow().clone();
            if let Some(now) = self.spi.recheck(&p.plan, &then)? {
                self.cat = now.clone();
                *p.valid_for.borrow_mut() = now;
                return Ok(p);
            }
            self.cat = self.spi.catalog()?;
        }
        let hooks = Hooks {
            es: self,
            ns: e.ns,
            params: RefCell::new(Vec::new()),
        };
        let mode = e.mode;
        let plan = self.spi.prepare(&e.query, mode, Some(&hooks))?;
        let mut params = hooks.params.take();
        params.sort();
        params.dedup();
        let params = params
            .into_iter()
            .map(|d| Ok((d, self.datum_type_info(d)?.0)))
            .collect::<Result<Vec<_>>>()?;
        let simple = plan.is_simple();
        let p = Rc::new(CachedPlan {
            valid_for: RefCell::new(plan.catalog.clone()),
            plan,
            simple,
            params,
            enrs: self.enrs.clone(),
        });
        *e.plan.borrow_mut() = Some(p.clone());
        Ok(p)
    }

    /// The parameter values a plan reads (`setup_param_list`).
    fn param_values(&self, p: &CachedPlan) -> Result<Vec<Option<Datum>>> {
        let mut v = vec![None; self.func.datums.len()];
        for &(d, _) in &p.params {
            v[d] = self.datum_value(d)?;
        }
        Ok(v)
    }

    /// Run expression or statement `id` (SPI_execute_plan).
    fn run_expr(&mut self, id: ExprId, limit: u64) -> Result<(Res, bool)> {
        self.run_query(id, limit, false)
    }

    /// Run `id`; `as_expr`: for `exec_eval_expr`, the only caller that
    /// takes the simple-expression path (statements always go via SPI).
    fn run_query(&mut self, id: ExprId, limit: u64, as_expr: bool) -> Result<(Res, bool)> {
        let e = &self.func.exprs[id];
        let (mode, q) = (e.mode, e.query.clone());
        let p = self.spi_call(mode, &q, true, |s| s.plan(id))?;
        if p.plan.stmts.iter().any(|st| {
            matches!(st, query::spi::SpiStmt::Utility(raw) if matches!(raw.stmt, ast::Stmt::Transaction(_)))
        }) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "unsupported transaction command in PL/pgSQL"
            ));
        }
        let params = self.param_values(&p)?;
        // A simple expression already being evaluated up the stack
        // (recursion) runs through SPI (exec_eval_simple_expr).
        let simple = as_expr && p.simple && !e.simple_in_use.get();
        // ponytail: stock folds constant simple expressions at plan time,
        // inside SPI (so its context line); we only run them. A simple
        // expression without variables stands in for "folded".
        let spi_ctx = !simple || p.params.is_empty();
        if simple {
            e.simple_in_use.set(true);
        }
        // Runs with the catalogs the plan was made with (a cached plan
        // keeps its row layouts, as stock's cached ExprState does); name
        // lookups read the session's current ones themselves.
        let r = self.spi_call(mode, &q, spi_ctx, |s| {
            s.spi
                .execute(&p.plan, &host::to_host_row(&params), limit)
                .map(host::res)
        });
        if simple {
            e.simple_in_use.set(false);
        }
        Ok((r?, simple))
    }

    /// `exec_eval_expr`: a single value, its type and typmod.
    fn eval_expr(&mut self, id: ExprId) -> Result<(Option<Datum>, Oid, i32)> {
        let (r, _) = self.run_query(id, 0, true)?;
        let q = &self.func.exprs[id].query;
        let query_ctx = |e: PgError| {
            add_context(
                e,
                Msg {
                    id: "query: %s",
                    args: vec![Arg::from(q)],
                },
            )
        };
        if r.kind != SpiKind::Select {
            return Err(query_ctx(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "query did not return data"
            )));
        }
        if r.columns.len() != 1 {
            let n = r.columns.len() as i32;
            return Err(query_ctx(if n == 1 {
                error!(sqlstate::SYNTAX_ERROR, "query returned %d column", n)
            } else {
                error!(sqlstate::SYNTAX_ERROR, "query returned %d columns", n)
            }));
        }
        let (t, m) = (r.columns[0].typ, r.columns[0].typmod);
        match r.rows.len() {
            0 => Ok((None, t, m)),
            1 => Ok((
                r.rows
                    .into_iter()
                    .next()
                    .unwrap()
                    .into_iter()
                    .next()
                    .flatten(),
                t,
                m,
            )),
            _ => Err(query_ctx(error!(
                sqlstate::CARDINALITY_VIOLATION,
                "query returned more than one row"
            ))),
        }
    }

    /// `exec_eval_boolean` (NULL counts as false where callers test it).
    fn eval_bool(&mut self, id: ExprId) -> Result<Option<bool>> {
        let (v, t, m) = self.eval_expr(id)?;
        let v = self.cast(v, t, m, BOOL, -1)?;
        Ok(v.map(|d| d.as_bool()))
    }

    /// `exec_eval_integer`.
    fn eval_int(&mut self, id: ExprId) -> Result<Option<i32>> {
        let (v, t, m) = self.eval_expr(id)?;
        let v = self.cast(v, t, m, INT4, -1)?;
        Ok(v.map(|d| d.as_i32()))
    }

    /// `exec_assign_expr`.
    fn assign_expr(&mut self, target: Dno, id: ExprId) -> Result<()> {
        let (v, t, m) = self.eval_expr(id)?;
        if let (nodes::Datum::Rec(r), Some(d)) = (&self.func.datums[target], &v)
            && let Some(src) = self.er_source(target, id, d)?
            && self.move_er_to_er(target, r.rectypeid, src)?
        {
            return Ok(());
        }
        self.assign_value(target, v, t, m)
    }

    /// The record variable whose expanded record expression `id` passed
    /// through as its value `d` (stock hands `r2 := r1` the expanded
    /// record itself): its only parameter but the target, when `d` is that variable's
    /// value unchanged.
    fn er_source(&self, target: Dno, id: ExprId, d: &Datum) -> Result<Option<Dno>> {
        let plan = self.func.exprs[id].plan.borrow().clone();
        let Some(p) = plan else { return Ok(None) };
        // an assignment's plan also reads its target
        let mut srcs = p.params.iter().map(|&(d, _)| d).filter(|&d| d != target);
        let (Some(src), None) = (srcs.next(), srcs.next()) else {
            return Ok(None);
        };
        if !matches!(&self.vals[src], Val::Rec(Some(r)) if r.desc.is_some()) {
            return Ok(None);
        }
        let same = self
            .datum_value(src)?
            .is_some_and(|s| s.as_bytes() == d.as_bytes());
        Ok(same.then_some(src))
    }

    // ---- statements ----

    fn exec_stmts(&mut self, stmts: &'f [Stmt]) -> Result<Rc_> {
        for s in stmts {
            let rc = self.exec_stmt(s)?;
            if rc != Rc_::Ok {
                return Ok(rc);
            }
        }
        Ok(Rc_::Ok)
    }

    fn exec_stmt(&mut self, s: &'f Stmt) -> Result<Rc_> {
        errors::check_stack_depth()?;
        let save = self.err_stmt;
        self.err_stmt = Some(s);
        if self.spi.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        let rc = match &s.kind {
            StmtKind::Block(b) => self.exec_block(b, s.lineno)?,
            StmtKind::Assign { varno, expr } => {
                self.assign_expr(*varno, *expr)?;
                Rc_::Ok
            }
            StmtKind::Perform { expr } => {
                let (r, _) = self.run_expr(*expr, 0)?;
                self.set_found(r.processed != 0);
                self.eval_processed = r.processed;
                Rc_::Ok
            }
            StmtKind::Call { expr, is_call } => {
                let targets = if *is_call {
                    let e = &self.func.exprs[*expr];
                    let (mode, q) = (e.mode, e.query.clone());
                    self.spi_call(mode, &q, true, |s| s.plan(*expr))?;
                    self.call_targets(*expr)?
                } else {
                    Vec::new()
                };
                let (r, _) = self.run_expr(*expr, 0)?;
                if let Some(row) = r.rows.first() {
                    for (i, &d) in targets.iter().enumerate() {
                        let c = &r.columns[i];
                        self.assign_value(d, row.get(i).cloned().flatten(), c.typ, c.typmod)?;
                    }
                }
                self.eval_processed = r.processed;
                Rc_::Ok
            }
            StmtKind::GetDiag { is_stacked, items } => {
                self.exec_getdiag(*is_stacked, items)?;
                Rc_::Ok
            }
            StmtKind::If {
                cond,
                then_body,
                elsifs,
                else_body,
            } => {
                if self.eval_bool(*cond)? == Some(true) {
                    self.exec_stmts(then_body)?
                } else {
                    let mut done = None;
                    for (_, c, b) in elsifs {
                        if self.eval_bool(*c)? == Some(true) {
                            done = Some(self.exec_stmts(b)?);
                            break;
                        }
                    }
                    match done {
                        Some(rc) => rc,
                        None => self.exec_stmts(else_body)?,
                    }
                }
            }
            StmtKind::Case {
                t_expr,
                t_varno,
                whens,
                else_stmts,
            } => self.exec_case(*t_expr, *t_varno, whens, else_stmts.as_deref())?,
            StmtKind::Loop { label, body } => loop {
                let rc = self.exec_stmts(body)?;
                if let Some(rc) = self.loop_rc(rc, label.as_deref()) {
                    break rc;
                }
            },
            StmtKind::While { label, cond, body } => loop {
                if self.eval_bool(*cond)? != Some(true) {
                    break Rc_::Ok;
                }
                let rc = self.exec_stmts(body)?;
                if let Some(rc) = self.loop_rc(rc, label.as_deref()) {
                    break rc;
                }
            },
            StmtKind::ForI {
                label,
                var,
                lower,
                upper,
                step,
                reverse,
                body,
            } => self.exec_fori(
                label.as_deref(),
                *var,
                *lower,
                *upper,
                *step,
                *reverse,
                body,
            )?,
            StmtKind::ForS {
                label,
                var,
                query,
                body,
            } => {
                self.spi.partial.set(!self.atomic);
                let r = self.run_expr(*query, 0);
                self.spi.partial.set(false);
                let (r, _) = r?;
                if r.kind != SpiKind::Select && r.columns.is_empty() {
                    let q = &self.func.exprs[*query].query;
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "cannot open %s query as cursor",
                        query_kind(&r)
                    )
                    .detail("", vec![])
                    .hint("", vec![])
                    .pipe(|e| {
                        add_context(
                            e,
                            Msg {
                                id: "query: %s",
                                args: vec![Arg::from(q)],
                            },
                        )
                    }));
                }
                let dml = r.kind != SpiKind::Select;
                self.dml_loops += u32::from(dml);
                let rc = self.for_query(label.as_deref(), *var, r.columns, r.rows, r.error, body);
                self.dml_loops -= u32::from(dml);
                rc?
            }
            StmtKind::DynForS {
                label,
                var,
                query,
                params,
                body,
            } => {
                self.dyn_cursor = true;
                let r = self.dynamic(*query, params, 0, false);
                self.dyn_cursor = false;
                let r = r?;
                self.for_query(label.as_deref(), *var, r.columns, r.rows, None, body)?
            }
            StmtKind::ForC {
                label,
                var,
                curvar,
                argquery,
                body,
            } => {
                let name = self.open_cursor(*curvar, *argquery, None, None, &[], 0)?;
                let rc = self.for_cursor(label.as_deref(), *var, &name, body)?;
                // The loop closes the cursor; a bound unnamed cursor's
                // variable goes back to NULL.
                self.spi.cursor_close(&name)?;
                if let Val::Scalar { value, .. } = &mut self.vals[*curvar]
                    && self.unnamed_bound.contains(curvar)
                {
                    *value = None;
                }
                rc
            }
            StmtKind::ForeachA {
                label,
                varno,
                slice,
                expr,
                body,
            } => self.exec_foreach(label.as_deref(), *varno, *slice, *expr, body)?,
            StmtKind::Exit {
                is_exit,
                label,
                cond,
            } => {
                if let Some(c) = cond
                    && self.eval_bool(*c)? != Some(true)
                {
                    Rc_::Ok
                } else {
                    self.exitlabel = label.clone();
                    if *is_exit { Rc_::Exit } else { Rc_::Continue }
                }
            }
            StmtKind::Return { expr, retvarno } => self.exec_return(*expr, *retvarno)?,
            StmtKind::ReturnNext { expr, retvarno } => {
                self.exec_return_next(*expr, *retvarno)?;
                Rc_::Ok
            }
            StmtKind::ReturnQuery {
                query,
                dynquery,
                params,
            } => {
                self.exec_return_query(*query, *dynquery, params)?;
                Rc_::Ok
            }
            StmtKind::Raise {
                level,
                condname,
                message,
                params,
                options,
            } => {
                self.exec_raise(
                    *level,
                    condname.as_deref(),
                    message.as_deref(),
                    params,
                    options,
                )?;
                Rc_::Ok
            }
            StmtKind::Assert { cond, message } => {
                let check = self
                    .spi
                    .env
                    .guc
                    .guc()
                    .get("plpgsql.check_asserts")
                    .is_none_or(|v| v != "off" && v != "false");
                if check && self.eval_bool(*cond)? != Some(true) {
                    let mut msg = None;
                    if let Some(m) = message {
                        let (v, t, _) = self.eval_expr(*m)?;
                        if let Some(v) = v {
                            msg = Some(self.to_text(&v, t)?);
                        }
                    }
                    return Err(match msg {
                        Some(m) => error!(sqlstate::ASSERT_FAILURE, "%s", m),
                        None => error!(sqlstate::ASSERT_FAILURE, "assertion failed"),
                    });
                }
                Rc_::Ok
            }
            StmtKind::ExecSql {
                sqlstmt,
                into,
                strict,
                target,
            } => {
                self.exec_execsql(*sqlstmt, *into, *strict, *target)?;
                Rc_::Ok
            }
            StmtKind::DynExecute {
                query,
                into,
                strict,
                target,
                params,
            } => {
                let r = self.dynamic(*query, params, 0, false)?;
                self.eval_processed = r.processed;
                if *into {
                    let level = strict.then_some(Severity::Error);
                    self.assign_into(*target, *strict, level, false, &r, None)?;
                }
                Rc_::Ok
            }
            StmtKind::Open {
                curvar,
                options,
                argquery,
                query,
                dynquery,
                params,
            } => {
                self.open_cursor(*curvar, *argquery, *query, *dynquery, params, *options)?;
                Rc_::Ok
            }
            StmtKind::Fetch(f) => {
                self.exec_fetch(f)?;
                Rc_::Ok
            }
            StmtKind::Close { curvar } => {
                let name = self.cursor_name(*curvar)?;
                self.spi.cursor_close(&name)?;
                Rc_::Ok
            }
            StmtKind::Commit { chain } | StmtKind::Rollback { chain } => {
                self.exec_end_xact(matches!(&s.kind, StmtKind::Commit { .. }), *chain)?;
                Rc_::Ok
            }
        };
        self.err_stmt = save;
        Ok(rc)
    }

    /// `exec_stmt_commit` / `exec_stmt_rollback`: `SPI_commit` and friends.
    fn exec_end_xact(&mut self, commit: bool, chain: bool) -> Result<()> {
        // matches src/backend/executor/spi.c _SPI_commit
        if self.atomic {
            return Err(error!(
                sqlstate::INVALID_TRANSACTION_TERMINATION,
                "invalid transaction termination"
            ));
        }
        if self.spi.xact.nest_level() > 0 {
            return Err(if commit {
                error!(
                    sqlstate::INVALID_TRANSACTION_TERMINATION,
                    "cannot commit while a subtransaction is active"
                )
            } else {
                error!(
                    sqlstate::INVALID_TRANSACTION_TERMINATION,
                    "cannot roll back while a subtransaction is active"
                )
            });
        }
        // HoldPinnedPortals: the cursor runs to its end first.
        if let Some(e) = self.pending_err.take() {
            return Err(e);
        }
        if self.dml_loops > 0 {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot perform transaction commands inside a cursor loop that is not read-only"
            ));
        }
        for n in with_state(self.spi.session(), |st| st.pinned.clone()) {
            self.spi.cursor_hold(&n)?;
        }
        self.spi.end_transaction(commit, chain)?;
        self.cat = self.spi.catalog()?;
        Ok(())
    }

    /// `LOOP_RC_PROCESSING`: `Some(rc)` ends the loop with `rc`.
    fn loop_rc(&mut self, rc: Rc_, label: Option<&str>) -> Option<Rc_> {
        match rc {
            Rc_::Ok => None,
            Rc_::Return => Some(Rc_::Return),
            Rc_::Exit => match &self.exitlabel {
                None => Some(Rc_::Ok),
                Some(l) if Some(l.as_str()) == label => {
                    self.exitlabel = None;
                    Some(Rc_::Ok)
                }
                Some(_) => Some(Rc_::Exit),
            },
            Rc_::Continue => match &self.exitlabel {
                None => None,
                Some(l) if Some(l.as_str()) == label => {
                    self.exitlabel = None;
                    None
                }
                Some(_) => Some(Rc_::Continue),
            },
        }
    }

    /// `exec_stmt_block`.
    fn exec_block(&mut self, b: &'f Block, lineno: i32) -> Result<Rc_> {
        let _ = lineno;
        let func = self.func;
        self.err_text = Some("during statement block local variable initialization");
        for &n in &b.initvarnos {
            self.err_var_lineno = Some(match &func.datums[n] {
                nodes::Datum::Var(v) => v.lineno,
                nodes::Datum::Rec(r) => r.lineno,
                _ => 0,
            });
            match &func.datums[n] {
                nodes::Datum::Var(v) => {
                    if let Val::Scalar { value, .. } = &mut self.vals[n] {
                        *value = None;
                    }
                    if let Some(d) = v.default_val {
                        self.assign_expr(n, d)?;
                    } else if v.notnull {
                        return Err(error!(
                            sqlstate::NULL_VALUE_NOT_ALLOWED,
                            "variable \"%s\" declared NOT NULL cannot default to NULL", &v.refname
                        ));
                    } else if self
                        .cat
                        .typ(v.datatype.typoid)
                        .is_some_and(|t| t.typtype == b'd')
                    {
                        // the NULL meets the domain's NOT NULL
                        self.assign_value(n, None, 705, -1)?;
                    }
                }
                nodes::Datum::Rec(r) => {
                    let cat = self.cat.clone();
                    self.vals[n] = Val::Rec(self.empty_rec(&cat, r.rectypeid));
                    if let Some(d) = r.default_val {
                        self.assign_expr(n, d)?;
                    }
                }
                _ => {}
            }
        }
        self.err_var_lineno = None;
        let rc = match &b.exceptions {
            None => {
                self.err_text = None;
                self.exec_stmts(&b.body)?
            }
            Some(ex) => {
                self.err_text = Some("during statement block entry");
                // The block runs in a subtransaction, rolled back on error.
                let cat_before = self.cat.clone();
                let sub = self.spi.begin_subxact();
                self.err_text = None;
                match self.exec_stmts(&b.body) {
                    Ok(rc) => {
                        self.err_text = Some("during statement block exit");
                        self.spi.release_subxact(sub);
                        rc
                    }
                    Err(e) => {
                        let e = self.annotate(e);
                        self.err_text = Some("during exception cleanup");
                        self.spi.rollback_subxact(sub)?;
                        self.cat = cat_before;
                        let Some(handler) = ex
                            .exc_list
                            .iter()
                            .find(|h| matches_conditions(e.code, &h.conditions))
                        else {
                            return Err(e);
                        };
                        self.annotated = false;
                        let state = String::from_utf8_lossy(&e.code.0).into_owned();
                        let msg = e.message.render();
                        if let Val::Scalar { value, .. } = &mut self.vals[ex.sqlstate_varno] {
                            *value = Some(text_datum(&state));
                        }
                        if let Val::Scalar { value, .. } = &mut self.vals[ex.sqlerrm_varno] {
                            *value = Some(text_datum(&msg));
                        }
                        let saved = self.cur_error.replace(e);
                        self.err_text = None;
                        let rc = self.exec_stmts(&handler.action);
                        self.cur_error = saved;
                        rc?
                    }
                }
            }
        };
        self.err_text = None;
        Ok(match rc {
            Rc_::Exit => match (&self.exitlabel, &b.label) {
                (Some(x), Some(l)) if x == l => {
                    self.exitlabel = None;
                    Rc_::Ok
                }
                _ => Rc_::Exit,
            },
            rc => rc,
        })
    }

    /// `exec_stmt_case`.
    fn exec_case(
        &mut self,
        t_expr: Option<ExprId>,
        t_varno: Dno,
        whens: &'f [CaseWhen],
        else_stmts: Option<&'f [Stmt]>,
    ) -> Result<Rc_> {
        if let Some(t) = t_expr {
            let (v, typ, typmod) = self.eval_expr(t)?;
            let coll = self.cat.typ(typ).map_or(0, |t| t.typcollation);
            self.vals[t_varno] = Val::Scalar {
                value: v,
                typ,
                typmod,
                coll,
            };
        }
        for w in whens {
            if self.eval_bool(w.expr)? == Some(true) {
                if let Some(t) = t_expr {
                    let _ = t;
                    if let Val::Scalar { value, .. } = &mut self.vals[t_varno] {
                        *value = None;
                    }
                }
                return self.exec_stmts(&w.stmts);
            }
        }
        if t_expr.is_some()
            && let Val::Scalar { value, .. } = &mut self.vals[t_varno]
        {
            *value = None;
        }
        match else_stmts {
            Some(s) => self.exec_stmts(s),
            None => Err(error!(sqlstate::CASE_NOT_FOUND, "case not found")
                .hint("CASE statement is missing ELSE part.", vec![])),
        }
    }

    /// `exec_stmt_fori`.
    #[allow(clippy::too_many_arguments)]
    fn exec_fori(
        &mut self,
        label: Option<&str>,
        var: Dno,
        lower: ExprId,
        upper: ExprId,
        step: Option<ExprId>,
        reverse: bool,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        let Some(lo) = self.eval_int(lower)? else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "lower bound of FOR loop cannot be null"
            ));
        };
        let Some(hi) = self.eval_int(upper)? else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "upper bound of FOR loop cannot be null"
            ));
        };
        let mut by = 1i64;
        if let Some(s) = step {
            let Some(s) = self.eval_int(s)? else {
                return Err(error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "BY value of FOR loop cannot be null"
                ));
            };
            if s <= 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "BY value of FOR loop must be greater than zero"
                ));
            }
            by = s as i64;
        }
        let (mut i, end) = (lo as i64, hi as i64);
        let mut found = false;
        let mut rc = Rc_::Ok;
        loop {
            if (reverse && i < end) || (!reverse && i > end) {
                break;
            }
            found = true;
            if let Val::Scalar { value, .. } = &mut self.vals[var] {
                *value = Some(Datum::from_i32(i as i32));
            }
            let r = self.exec_stmts(body)?;
            if let Some(r) = self.loop_rc(r, label) {
                rc = r;
                break;
            }
            i = if reverse { i - by } else { i + by };
            if i < i32::MIN as i64 || i > i32::MAX as i64 {
                break;
            }
        }
        self.set_found(found);
        Ok(rc)
    }

    /// `exec_for_query` over rows already fetched.
    fn for_query(
        &mut self,
        label: Option<&str>,
        var: Dno,
        cols: Vec<SpiColumn>,
        rows: Vec<Row>,
        err: Option<PgError>,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        // A non-atomic loop fetches one row at a time, so the rows
        // before the error all run.
        let found = !rows.is_empty();
        let mut rc = Rc_::Ok;
        if rows.is_empty() {
            self.move_row(var, &cols, None)?;
        }
        let saved = std::mem::replace(&mut self.pending_err, err.clone());
        let mut broke = false;
        for r in &rows {
            let x = self
                .move_row(var, &cols, Some(r))
                .and_then(|()| self.exec_stmts(body));
            let x = match x {
                Ok(x) => x,
                Err(e) => {
                    self.pending_err = saved;
                    return Err(e);
                }
            };
            if let Some(x) = self.loop_rc(x, label) {
                rc = x;
                broke = true;
                break;
            }
        }
        self.pending_err = saved;
        if let (Some(e), false) = (err, broke) {
            return Err(e);
        }
        self.set_found(found);
        Ok(rc)
    }

    /// `exec_stmt_foreach_a`.
    fn exec_foreach(
        &mut self,
        label: Option<&str>,
        varno: Dno,
        slice: i32,
        expr: ExprId,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        let (v, t, _) = self.eval_expr(expr)?;
        let Some(v) = v else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "FOREACH expression must not be null"
            ));
        };
        let cat = self.cat.clone();
        let elem = cat.element_type(cat.base_type(t));
        if elem == 0 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "FOREACH expression must yield an array, not type %s",
                self.spi.format_type(&cat, t)
            ));
        }
        let einfo = query::exec::typeio::elem_info(&cat, elem)?;
        let arr = types::array::Array::decode(v.as_bytes(), &einfo)?;
        let ndim = arr.dims.len() as i32;
        if slice < 0 || slice > ndim {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "slice dimension (%d) is out of the valid range 0..%d", slice, ndim
            ));
        }
        let (vt, _, _) = self.datum_type_info(varno)?;
        let var_is_array = matches!(&self.func.datums[varno], nodes::Datum::Var(_))
            && cat.element_type(cat.base_type(vt)) != 0;
        if slice > 0 && !var_is_array {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "FOREACH ... SLICE loop variable must be of an array type"
            ));
        }
        if slice == 0 && var_is_array {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "FOREACH loop variable must not be of an array type"
            ));
        }
        // matches src/backend/utils/adt/arrayfuncs.c array_create_iterator:
        // a slice is the innermost `slice` dimensions, as an array.
        let (items, typ): (Vec<Option<Datum>>, Oid) = if slice > 0 {
            let k = (ndim - slice) as usize;
            let dims = arr.dims[k..].to_vec();
            let lbounds = arr.lbounds[k..].to_vec();
            let n: usize = dims.iter().map(|&d| d as usize).product();
            let arrtype = cat.base_type(t);
            let items = if n == 0 {
                Vec::new()
            } else {
                arr.items
                    .chunks(n)
                    .map(|c| {
                        let a = types::array::Array {
                            elemtype: arr.elemtype,
                            dims: dims.clone(),
                            lbounds: lbounds.clone(),
                            items: c.to_vec(),
                        };
                        Some(host::from_host(&a.encode(&einfo)))
                    })
                    .collect()
            };
            (items, arrtype)
        } else {
            (host::from_host_row(&arr.items), elem)
        };
        let mut rc = Rc_::Ok;
        let mut found = false;
        for e in items {
            found = true;
            self.assign_value(varno, e, typ, -1)?;
            let x = self.exec_stmts(body)?;
            if let Some(x) = self.loop_rc(x, label) {
                rc = x;
                break;
            }
        }
        self.set_found(found);
        Ok(rc)
    }

    /// `exec_stmt_return`.
    fn exec_return(&mut self, expr: Option<ExprId>, retvarno: Option<Dno>) -> Result<Rc_> {
        let func = self.func;
        if func.fn_retset {
            return Ok(Rc_::Return);
        }
        self.retval = None;
        self.rettype = VOID;
        if let Some(d) = retvarno {
            match &self.vals[d] {
                Val::Scalar { value, typ, .. } => {
                    self.retval = value.clone();
                    self.rettype = *typ;
                    if func.fn_retistuple {
                        // A single OUT parameter of a composite type, or
                        // a scalar where a row is expected.
                        if value.is_some() {
                            return Err(error!(
                                sqlstate::DATATYPE_MISMATCH,
                                "cannot return non-composite value from function returning composite type"
                            ));
                        }
                    }
                }
                // a record variable where a scalar is expected: its value
                // is cast like any other (exec_stmt_return's generic path)
                _ if !func.fn_retistuple => {
                    self.retval = self.datum_value(d)?;
                    self.rettype = self.datum_type_info(d)?.0;
                }
                // an expanded record: its tuple, formed with its own
                // descriptor (read with the type's at function exit)
                Val::Rec(Some(r)) if r.desc.is_some() && r.values.is_some() => {
                    self.ret_datum = self.form_record(&r.clone())?.map(|d| (d, true));
                }
                _ => {
                    let (cols, vals) = self.row_of(d)?;
                    self.rettuple = match vals {
                        Some(v) => Some(self.coerce_row(&cols, v)?),
                        None => None,
                    };
                    self.rettuple_cols = Some(cols);
                }
            }
            return Ok(Rc_::Return);
        }
        if let Some(e) = expr {
            let (v, t, _) = self.eval_expr(e)?;
            if func.fn_retistuple
                && let Some(d) = &v
            {
                let bt = self.cat.base_type(t);
                if bt != RECORD && self.cat.typ(bt).is_none_or(|ty| ty.typtype != b'c') {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "cannot return non-composite value from function returning composite type"
                    ));
                }
                self.ret_datum = Some((d.clone(), false));
                return Ok(Rc_::Return);
            }
            self.retval = v;
            self.rettype = t;
        }
        Ok(Rc_::Return)
    }

    /// matches tupconvert.c convert_tuples_by_position: a returned row
    /// expression's column types must equal the result type's (no casts).
    fn check_row_types(&self, cols: &[SpiColumn]) -> Result<()> {
        let cat = self.cat.clone();
        let Some(t) = cat
            .typ(cat.base_type(self.func.fn_rettype))
            .filter(|t| t.typrelid != 0)
        else {
            return Ok(());
        };
        let want = cat.columns(t.typrelid).iter().filter(|a| !a.attisdropped);
        if want.clone().count() != cols.len() {
            return Ok(()); // coerce_row reports the count mismatch
        }
        for (i, (a, c)) in want.zip(cols).enumerate() {
            if a.atttypid != c.typ {
                let sp = self.spi.sp();
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "returned record type does not match expected record type"
                )
                .detail(
                    "Returned type %s does not match expected type %s in column \"%s\" (position %d).",
                    vec![
                        Arg::from(query::analyze::format_type_be(&cat, sp, c.typ)),
                        Arg::from(query::analyze::format_type_be(&cat, sp, a.atttypid)),
                        Arg::from(a.attname.clone()),
                        Arg::from(i as i32 + 1),
                    ],
                ));
            }
        }
        Ok(())
    }

    /// A row of columns `cols` as the function's result row type.
    fn coerce_row(&mut self, cols: &[SpiColumn], v: Row) -> Result<Row> {
        let Some(want) = self.result_cols.clone() else {
            return Ok(v);
        };
        if want.len() != cols.len() {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "returned record type does not match expected record type"
            )
            .detail(
                "Number of returned columns (%d) does not match expected column count (%d).",
                vec![Arg::from(cols.len() as i32), Arg::from(want.len() as i32)],
            ));
        }
        let mut out = Vec::with_capacity(want.len());
        for (i, (t, m)) in want.iter().enumerate() {
            out.push(self.cast(v[i].clone(), cols[i].typ, cols[i].typmod, *t, *m)?);
        }
        Ok(out)
    }

    /// `exec_stmt_return_next`.
    fn exec_return_next(&mut self, expr: Option<ExprId>, retvarno: Option<Dno>) -> Result<()> {
        let func = self.func;
        if !func.fn_retset {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "cannot use RETURN NEXT in a non-SETOF function"
            ));
        }
        let row = if let Some(d) = retvarno {
            match &self.vals[d] {
                Val::Scalar {
                    value, typ, typmod, ..
                } => {
                    if func.fn_retistuple {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "wrong result type supplied in RETURN NEXT"
                        ));
                    }
                    let (v, t, m) = (value.clone(), *typ, *typmod);
                    vec![self.cast(v, t, m, func.fn_rettype, -1)?]
                }
                _ => {
                    let (cols, vals) = self.row_of(d)?;
                    let n = cols.len();
                    self.coerce_row(&cols, vals.unwrap_or_else(|| vec![None; n]))?
                }
            }
        } else if let Some(e) = expr {
            if func.fn_retistuple {
                let (v, _, _) = self.eval_expr(e)?;
                match v {
                    Some(d) => {
                        let (cols, row) = self.datum_row(&d)?;
                        self.coerce_row(&cols, row)?
                    }
                    None => vec![None; self.result_cols.as_ref().map_or(0, Vec::len)],
                }
            } else {
                let (v, t, m) = self.eval_expr(e)?;
                vec![self.cast(v, t, m, func.fn_rettype, -1)?]
            }
        } else {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "RETURN NEXT must have a parameter"
            ));
        };
        self.tuple_rows.push(row);
        Ok(())
    }

    /// `exec_stmt_return_query`.
    fn exec_return_query(
        &mut self,
        query: Option<ExprId>,
        dynquery: Option<ExprId>,
        params: &[ExprId],
    ) -> Result<()> {
        let r = match (query, dynquery) {
            (Some(q), _) => {
                // SPI's must_return_tuples, checked before it runs.
                let e = &self.func.exprs[q];
                let (mode, text) = (e.mode, e.query.clone());
                self.spi_call(mode, &text, true, |s| {
                    let p = s.plan(q)?;
                    if !p.plan.returns_tuples() {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "%s query does not return tuples",
                            command_tag(&p.plan)
                        ));
                    }
                    Ok(())
                })?;
                self.run_expr(q, 0)?.0
            }
            (None, Some(d)) => self.dynamic(d, params, 0, true)?,
            _ => unreachable!(),
        };
        let func = self.func;
        let want: Vec<(Oid, i32)> = match &self.result_cols {
            Some(w) if func.fn_retistuple => w.clone(),
            _ => vec![(func.fn_rettype, -1)],
        };
        if r.columns.len() != want.len() {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "structure of query does not match function result type"
            )
            .detail(
                "Number of returned columns (%d) does not match expected column count (%d).",
                vec![
                    Arg::from(r.columns.len() as i32),
                    Arg::from(want.len() as i32),
                ],
            ));
        }
        for (i, (c, (t, _))) in r.columns.iter().zip(&want).enumerate() {
            if c.typ != *t && !self.binary_coercible(c.typ, *t) {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "structure of query does not match function result type"
                )
                .detail(
                    "Returned type %s does not match expected type %s in column %d.",
                    vec![
                        Arg::from(self.spi.format_type(&self.cat, c.typ)),
                        Arg::from(self.spi.format_type(&self.cat, *t)),
                        Arg::from(i as i32 + 1),
                    ],
                ));
            }
        }
        self.eval_processed = r.processed;
        self.set_found(r.processed != 0);
        self.tuple_rows.extend(r.rows);
        Ok(())
    }

    /// Same type modulo domains (enough for `convert_tuples_by_position`).
    fn binary_coercible(&self, a: Oid, b: Oid) -> bool {
        self.cat.base_type(a) == self.cat.base_type(b)
    }

    /// `exec_stmt_raise`.
    fn exec_raise(
        &mut self,
        level: Severity,
        condname: Option<&str>,
        message: Option<&str>,
        params: &[ExprId],
        options: &[(RaiseOpt, ExprId)],
    ) -> Result<()> {
        if condname.is_none() && message.is_none() && options.is_empty() {
            if let Some(e) = &self.cur_error {
                self.annotated = true;
                return Err(e.clone());
            }
            return Err(error!(
                sqlstate::STACKED_DIAGNOSTICS_ACCESSED_WITHOUT_ACTIVE_HANDLER,
                "RAISE without parameters cannot be used outside an exception handler"
            ));
        }
        let mut code: Option<[u8; 5]> = None;
        let mut cond = None;
        if let Some(c) = condname {
            code = Some(Compiler::recognize_err_condition(c, true)?);
            cond = Some(c.to_string());
        }
        let mut text = None;
        if let Some(m) = message {
            let mut s = String::new();
            let mut ps = params.iter();
            let mut it = m.chars().peekable();
            while let Some(ch) = it.next() {
                if ch != '%' {
                    s.push(ch);
                    continue;
                }
                if it.peek() == Some(&'%') {
                    it.next();
                    s.push('%');
                    continue;
                }
                let Some(&p) = ps.next() else {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "unexpected RAISE parameter list length"
                    ));
                };
                let (v, t, _) = self.eval_expr(p)?;
                match v {
                    None => s.push_str("<NULL>"),
                    Some(v) => s.push_str(&self.to_text(&v, t)?),
                }
            }
            text = Some(s);
        }
        let mut f: [Option<String>; 8] = Default::default();
        for (o, e) in options {
            let (v, t, _) = self.eval_expr(*e)?;
            let Some(v) = v else {
                return Err(error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "RAISE statement option cannot be null"
                ));
            };
            let s = self.to_text(&v, t)?;
            let dup = || {
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "RAISE option already specified: %s",
                    o.name()
                )
            };
            match o {
                RaiseOpt::Errcode => {
                    if code.is_some() {
                        return Err(dup());
                    }
                    code = Some(Compiler::recognize_err_condition(&s, true)?);
                    cond = Some(s);
                }
                RaiseOpt::Message => {
                    if text.is_some() {
                        return Err(dup());
                    }
                    text = Some(s);
                }
                o => {
                    let i = *o as usize - 2;
                    if f[i].is_some() {
                        return Err(dup());
                    }
                    f[i] = Some(s);
                }
            }
        }
        if code.is_none() && level >= Severity::Error {
            code = Some(*b"P0001");
        }
        let text = match text {
            Some(t) => t,
            None => match cond {
                Some(c) => c,
                None => String::from_utf8_lossy(&code.unwrap_or(*b"00000")).into_owned(),
            },
        };
        let code = SqlState(code.unwrap_or(match level {
            Severity::Warning => *b"01000",
            _ => *b"00000",
        }));
        let mut e = PgError::new(level, code, "%s", vec![Arg::from(text)]);
        let [detail, hint, column, constraint, datatype, table, schema, _] = f;
        if let Some(d) = detail {
            e = e.detail("%s", vec![Arg::from(d)]);
        }
        if let Some(h) = hint {
            e = e.hint("%s", vec![Arg::from(h)]);
        }
        e.column = column;
        e.constraint = constraint;
        e.datatype = datatype;
        e.table = table;
        e.schema = schema;
        if level >= Severity::Error {
            return Err(e);
        }
        let e = add_context(e, self.context_line());
        self.spi.notice(e);
        Ok(())
    }

    /// `make_callstmt_target`: the variables a CALL's OUT values go to.
    // matches src/pl/plpgsql/src/pl_exec.c make_callstmt_target
    fn call_targets(&mut self, expr: ExprId) -> Result<Vec<Dno>> {
        let p = self.plan(expr)?;
        let Some(query::spi::SpiStmt::Call { func, outargs, .. }) = p.plan.stmts.last() else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "query for CALL statement is not a CallStmt"
            ));
        };
        let proc = self.cat.proc(func.funcid).cloned();
        let modes = proc
            .as_ref()
            .and_then(|p| p.proargmodes.clone())
            .unwrap_or_default();
        let names = proc
            .as_ref()
            .and_then(|p| p.proargnames.clone())
            .unwrap_or_default();
        let mut out = Vec::new();
        for (i, m) in modes.iter().enumerate() {
            if !matches!(m, b'o' | b'b') {
                continue;
            }
            match outargs.get(out.len()) {
                Some(qn::Expr::Param(qn::Param {
                    paramkind: qn::ParamKind::Extern,
                    paramid,
                    ..
                })) => {
                    let dno = (*paramid - 1) as Dno;
                    self.check_assignable(dno)?;
                    out.push(dno);
                }
                _ => {
                    return Err(match names.get(i).filter(|n| !n.is_empty()) {
                        Some(n) => error!(
                            sqlstate::SYNTAX_ERROR,
                            "procedure parameter \"%s\" is an output parameter but corresponding argument is not writable",
                            n.as_str()
                        ),
                        None => error!(
                            sqlstate::SYNTAX_ERROR,
                            "procedure parameter %d is an output parameter but corresponding argument is not writable",
                            i as i32 + 1
                        ),
                    });
                }
            }
        }
        Ok(out)
    }

    /// `exec_check_assignable`.
    fn check_assignable(&self, dno: Dno) -> Result<()> {
        match &self.func.datums[dno] {
            nodes::Datum::Var(nodes::Var {
                isconst: true,
                refname,
                ..
            })
            | nodes::Datum::Rec(nodes::Rec {
                isconst: true,
                refname,
                ..
            }) => Err(error!(
                sqlstate::ERROR_IN_ASSIGNMENT,
                "variable \"%s\" is declared CONSTANT",
                refname.as_str()
            )),
            nodes::Datum::RecField(f) => self.check_assignable(f.recparentno),
            _ => Ok(()),
        }
    }

    /// `exec_stmt_execsql`.
    fn exec_execsql(
        &mut self,
        id: ExprId,
        into: bool,
        strict: bool,
        target: Option<Dno>,
    ) -> Result<()> {
        let too_many = self.xcheck(crate::comp::XCHECK_TOOMANYROWS);
        let (r, _) = self.run_expr(id, 0)?;
        self.eval_processed = r.processed;
        if !matches!(r.kind, SpiKind::Utility) {
            self.set_found(r.processed != 0);
        }
        if into {
            let mod_stmt = matches!(
                r.kind,
                SpiKind::Insert | SpiKind::Update | SpiKind::Delete | SpiKind::Merge
            );
            let level = if strict || mod_stmt {
                Some(Severity::Error)
            } else {
                too_many
            };
            self.assign_into(target, strict, level, true, &r, Some(id))?;
        } else if r.kind == SpiKind::Utility && !r.columns.is_empty() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "query has no destination for result data"
            ));
        } else if r.kind == SpiKind::Select {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "query has no destination for result data"
            )
            .hint(
                "If you want to discard the results of a SELECT, use PERFORM instead.",
                vec![],
            ));
        }
        Ok(())
    }

    /// `format_expr_params` (`expr`) or `format_preparedparamsdata` (the
    /// last EXECUTE's USING values): the DETAIL of print_strict_params.
    fn strict_params(&mut self, expr: Option<ExprId>) -> Result<Option<String>> {
        let quote = |s: String| format!("'{}'", s.replace('\'', "''"));
        let mut out = Vec::new();
        match expr {
            Some(id) => {
                let p = self.plan(id)?;
                if p.params.is_empty() {
                    return Ok(None);
                }
                for &(d, _) in &p.params {
                    let v = match self.datum_value(d)? {
                        None => "NULL".to_string(),
                        Some(v) => quote(self.to_text(&v, self.datum_type_info(d)?.0)?),
                    };
                    out.push(format!("{} = {}", self.func.datums[d].refname(), v));
                }
            }
            None => {
                if self.dyn_params.is_empty() {
                    return Ok(None);
                }
                for (i, (v, t)) in self.dyn_params.iter().enumerate() {
                    let v = match v {
                        None => "NULL".to_string(),
                        Some(v) => quote(self.to_text(v, *t)?),
                    };
                    out.push(format!("${} = {}", i + 1, v));
                }
            }
        }
        Ok(Some(out.join(", ")))
    }

    /// The INTO part of a statement: check the row count and assign.
    /// `too_many`: the level more than one row reports at; `strict`:
    /// no rows is an error.
    fn assign_into(
        &mut self,
        target: Option<Dno>,
        strict: bool,
        too_many: Option<Severity>,
        hint: bool,
        r: &Res,
        expr: Option<ExprId>,
    ) -> Result<()> {
        if r.columns.is_empty() && r.kind != SpiKind::Select {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "INTO used with a command that cannot return data"
            ));
        }
        let target = target.expect("INTO target");
        let detail = |es: &mut Self, mut e: PgError| -> Result<PgError> {
            if es.func.print_strict_params
                && let Some(d) = es.strict_params(expr)?
            {
                e = e.detail("parameters: %s", args![d]);
            }
            Ok(e)
        };
        if r.rows.is_empty() {
            if strict {
                let e = error!(sqlstate::NO_DATA_FOUND, "query returned no rows");
                return Err(detail(self, e)?);
            }
            return self.move_row_or_scalar(target, &r.columns, None);
        }
        if r.rows.len() > 1
            && let Some(level) = too_many
        {
            let e = PgError::new(
                level,
                sqlstate::TOO_MANY_ROWS,
                "query returned more than one row",
                vec![],
            );
            let mut e = detail(self, e)?;
            if hint {
                e = e.hint(
                    "Make sure the query returns a single row, or use LIMIT 1.",
                    vec![],
                );
            }
            self.report(e)?;
        }
        let row = r.rows[0].clone();
        self.move_row_or_scalar(target, &r.columns, Some(&row))
    }

    fn move_row_or_scalar(
        &mut self,
        target: Dno,
        cols: &[SpiColumn],
        row: Option<&Row>,
    ) -> Result<()> {
        self.move_row(target, cols, row)
    }

    /// EXECUTE's query: the string, run with the USING values.
    fn dynamic(
        &mut self,
        query: ExprId,
        params: &[ExprId],
        limit: u64,
        must_return_tuples: bool,
    ) -> Result<Res> {
        let (sql, vals, hooks) = self.dyn_query(query, params)?;
        // EXECUTE doesn't allow transaction control in what it runs.
        let nonatomic = self.spi.nonatomic.replace(false);
        let r = self.dynamic_run(&sql, &hooks, &vals, limit, must_return_tuples);
        self.spi.nonatomic.set(nonatomic);
        r
    }

    /// EXECUTE's query string and USING values (and their types).
    fn dyn_query(
        &mut self,
        query: ExprId,
        params: &[ExprId],
    ) -> Result<(String, Vec<Option<Datum>>, FixedParams)> {
        let (v, t, _) = self.eval_expr(query)?;
        let Some(v) = v else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "query string argument of EXECUTE is null"
            ));
        };
        let sql = self.to_text(&v, t)?;
        let mut vals = Vec::new();
        let mut types = Vec::new();
        for &p in params {
            let (v, t, _) = self.eval_expr(p)?;
            vals.push(v);
            types.push(if t == UNKNOWN { TEXT } else { t });
        }
        self.dyn_params = vals.iter().cloned().zip(types.iter().copied()).collect();
        Ok((sql, vals, FixedParams { types }))
    }

    fn dynamic_run(
        &mut self,
        sql: &str,
        hooks: &FixedParams,
        vals: &[Option<Datum>],
        limit: u64,
        must_return_tuples: bool,
    ) -> Result<Res> {
        self.spi_call(RawParseMode::Default, sql, true, |s| {
            s.spi.execute_oneshot(
                sql,
                RawParseMode::Default,
                Some(hooks),
                &host::to_host_row(vals),
                limit,
                &mut |plan, last| {
                    for st in &plan.stmts {
                        if let query::spi::SpiStmt::Utility(raw) = st
                            && matches!(raw.stmt, ast::Stmt::Transaction(_))
                        {
                            s.skip_spi_ctx = true;
                            return Err(error!(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "EXECUTE of transaction commands is not implemented"
                            ));
                        }
                        if let query::spi::SpiStmt::Planned { .. } = st
                            && is_select_into(sql)
                        {
                            return Err(error!(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "EXECUTE of SELECT ... INTO is not implemented"
                            )
                            .hint(
                                "You might want to use EXECUTE ... INTO or EXECUTE CREATE TABLE ... AS instead.",
                                vec![],
                            ));
                        }
                    }
                    if last && must_return_tuples && !plan.returns_tuples() {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "%s query does not return tuples",
                            command_tag(plan)
                        ));
                    }
                    // (parsed: what follows is the portal starting up)
                    s.skip_spi_ctx |= s.dyn_cursor;
                    Ok(())
                },
            )
            .map(host::res)
        })
    }

    /// `exec_stmt_getdiag`.
    fn exec_getdiag(&mut self, is_stacked: bool, items: &[(Dno, DiagKind)]) -> Result<()> {
        if is_stacked && self.cur_error.is_none() {
            return Err(error!(
                sqlstate::STACKED_DIAGNOSTICS_ACCESSED_WITHOUT_ACTIVE_HANDLER,
                "GET STACKED DIAGNOSTICS cannot be used outside an exception handler"
            ));
        }
        for &(target, kind) in items {
            let e = self.cur_error.as_ref();
            let text = |s: Option<String>| (Some(text_datum(&s.unwrap_or_default())), TEXT);
            let (v, t) = match kind {
                DiagKind::RowCount => (Some(Datum::from_i64(self.eval_processed as i64)), 20),
                DiagKind::RoutineOid => (Some(Datum::from_oid(self.func.fn_oid)), 26),
                DiagKind::Context => {
                    let mut lines = vec![self.context_line().render()];
                    with_state(self.spi.session(), |st| {
                        lines.extend(st.ctx_stack.iter().rev().map(Msg::render))
                    });
                    text(Some(lines.join("\n")))
                }
                DiagKind::ErrorContext => text(e.and_then(|e| e.context.as_ref().map(Msg::render))),
                DiagKind::ErrorDetail => text(e.and_then(|e| e.detail.as_ref().map(Msg::render))),
                DiagKind::ErrorHint => text(e.and_then(|e| e.hint.as_ref().map(Msg::render))),
                DiagKind::ReturnedSqlstate => {
                    text(e.map(|e| String::from_utf8_lossy(&e.code.0).into_owned()))
                }
                DiagKind::MessageText => text(e.map(|e| e.message.render())),
                DiagKind::ColumnName => text(e.and_then(|e| e.column.clone())),
                DiagKind::ConstraintName => text(e.and_then(|e| e.constraint.clone())),
                DiagKind::DatatypeName => text(e.and_then(|e| e.datatype.clone())),
                DiagKind::TableName => text(e.and_then(|e| e.table.clone())),
                DiagKind::SchemaName => text(e.and_then(|e| e.schema.clone())),
            };
            self.assign_value(target, v, t, -1)?;
        }
        Ok(())
    }

    // ---- cursors ----

    /// The portal name in a cursor variable.
    fn cursor_name(&self, curvar: Dno) -> Result<String> {
        match &self.vals[curvar] {
            Val::Scalar { value: Some(v), .. } => Ok(types::textout(v.as_bytes())),
            _ => Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "cursor variable \"%s\" is null",
                self.func.datums[curvar].refname()
            )),
        }
    }

    /// `exec_stmt_open` (and a cursor FOR loop's open): open the query as
    /// a session portal (`SPI_cursor_open`); returns its name.
    fn open_cursor(
        &mut self,
        curvar: Dno,
        argquery: Option<ExprId>,
        query: Option<ExprId>,
        dynquery: Option<ExprId>,
        params: &[ExprId],
        options: i32,
    ) -> Result<String> {
        let func = self.func;
        let name = match &self.vals[curvar] {
            Val::Scalar { value: Some(v), .. } => {
                let n = types::textout(v.as_bytes());
                if self.spi.cursor_exists(&n)? {
                    return Err(error!(
                        sqlstate::DUPLICATE_CURSOR,
                        "cursor \"%s\" already in use", n
                    ));
                }
                n
            }
            _ => {
                // matches src/backend/utils/mmgr/portalmem.c CreateNewPortal
                let n = loop {
                    let n = with_state(self.spi.session(), |st| {
                        st.unnamed_portals += 1;
                        format!("<unnamed portal {}>", st.unnamed_portals)
                    });
                    if !self.spi.cursor_exists(&n)? {
                        break n;
                    }
                };
                self.unnamed_bound.push(curvar);
                n
            }
        };
        let decl = match &func.datums[curvar] {
            nodes::Datum::Var(v) => v.cursor.clone(),
            _ => None,
        };
        let opts = options | decl.as_ref().map_or(0, |c| c.options);
        // the portal exists (PORTAL_NEW/DEFINED) while its query is planned
        self.spi
            .session()
            .setting_up
            .borrow_mut()
            .push(name.clone());
        let r = self.open_cursor_query(&name, opts, query, dynquery, params, &decl, argquery);
        self.spi.session().setting_up.borrow_mut().pop();
        r?;
        if self.unnamed_bound.last() == Some(&curvar)
            && matches!(self.vals[curvar], Val::Scalar { value: None, .. })
            && let Err(e) = self.check_assignable(curvar)
        {
            self.unnamed_bound.pop();
            return Err(e);
        }
        if let Val::Scalar { value, .. } = &mut self.vals[curvar] {
            *value = Some(text_datum(&name));
        }
        Ok(name)
    }

    /// Open OPEN's query as portal `name`.
    #[allow(clippy::too_many_arguments)]
    fn open_cursor_query(
        &mut self,
        name: &str,
        opts: i32,
        query: Option<ExprId>,
        dynquery: Option<ExprId>,
        params: &[ExprId],
        decl: &Option<nodes::CursorDecl>,
        argquery: Option<ExprId>,
    ) -> Result<()> {
        let q = if let Some(q) = query {
            q
        } else if let Some(d) = dynquery {
            // exec_dynquery_with_params + SPI_cursor_parse_open
            let (sql, vals, hooks) = self.dyn_query(d, params)?;
            let mode = RawParseMode::Default;
            let plan = self.spi_call(mode, &sql, true, |s| {
                s.spi.prepare(&sql, mode, Some(&hooks))
            })?;
            Spi::check_cursor_plan(&plan)?;
            return self.spi_call(mode, &sql, true, |s| {
                s.spi
                    .cursor_open(name, &plan, &host::to_host_row(&vals), opts)
            });
        } else if let Some(c) = decl {
            if let Some(a) = argquery {
                // Assign the arguments to the cursor's argument variables.
                let (r, _) = self.run_expr(a, 0)?;
                let row = r.rows.first().cloned();
                if let Some(ar) = c.argrow {
                    self.move_row(ar, &r.columns, row.as_ref())?;
                }
            }
            c.query
        } else {
            unreachable!("OPEN without a query")
        };
        let e = &self.func.exprs[q];
        let (mode, sql) = (e.mode, e.query.clone());
        let p = self.spi_call(mode, &sql, true, |s| s.plan(q))?;
        Spi::check_cursor_plan(&p.plan)?;
        let vals = self.param_values(&p)?;
        self.spi_call(mode, &sql, true, |s| {
            s.spi
                .cursor_open(name, &p.plan, &host::to_host_row(&vals), opts)
        })
    }

    /// `exec_stmt_fetch` (FETCH and MOVE).
    fn exec_fetch(&mut self, f: &nodes::Fetch) -> Result<()> {
        let name = self.cursor_name(f.curvar)?;
        let mut how_many = f.how_many;
        if let Some(e) = f.expr {
            match self.eval_int(e)? {
                Some(n) => how_many = n as i64,
                None => {
                    return Err(error!(
                        sqlstate::NULL_VALUE_NOT_ALLOWED,
                        "relative or absolute cursor position is null"
                    ));
                }
            }
        }
        let dir = match f.direction {
            FetchDir::Forward => ast::FetchDirection::Forward,
            FetchDir::Backward => ast::FetchDirection::Backward,
            FetchDir::Absolute => ast::FetchDirection::Absolute,
            FetchDir::Relative => ast::FetchDirection::Relative,
        };
        let (cols, rows, n) = self.fetch(&name, dir, how_many, f.is_move)?;
        if f.is_move {
            self.eval_processed = n;
            self.set_found(n != 0);
        } else {
            let target = f.target.expect("FETCH target");
            self.move_row(target, &cols, rows.first())?;
            self.eval_processed = rows.len() as u64;
            self.set_found(!rows.is_empty());
        }
        Ok(())
    }

    /// `exec_for_query` over cursor `name`, a row at a time (the loop body
    /// may use `WHERE CURRENT OF`); the portal is pinned meanwhile.
    fn for_cursor(
        &mut self,
        label: Option<&str>,
        var: Dno,
        name: &str,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        with_state(self.spi.session(), |st| st.pinned.push(name.into()));
        let r = self.for_cursor_rows(label, var, name, body);
        with_state(self.spi.session(), |st| st.pinned.pop());
        r
    }

    fn for_cursor_rows(
        &mut self,
        label: Option<&str>,
        var: Dno,
        name: &str,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        let fwd = ast::FetchDirection::Forward;
        let (cols, mut rows, _) = self.fetch(name, fwd, 1, false)?;
        let found = !rows.is_empty();
        if rows.is_empty() {
            self.move_row(var, &cols, None)?;
        }
        while let Some(r) = rows.pop() {
            self.move_row(var, &cols, Some(&r))?;
            let x = self.exec_stmts(body)?;
            if let Some(x) = self.loop_rc(x, label) {
                self.set_found(found);
                return Ok(x);
            }
            rows = self.fetch(name, fwd, 1, false)?.1;
        }
        self.set_found(found);
        Ok(Rc_::Ok)
    }
}

trait Pipe: Sized {
    fn pipe(self, f: impl FnOnce(Self) -> Self) -> Self {
        f(self)
    }
}
impl Pipe for PgError {}

fn query_kind(r: &Res) -> &'static str {
    match r.kind {
        SpiKind::Insert => "INSERT",
        SpiKind::Update => "UPDATE",
        SpiKind::Delete => "DELETE",
        SpiKind::Merge => "MERGE",
        _ => "utility",
    }
}

/// A dynamic SELECT with an INTO clause (`SPI_OK_SELINTO`).
/// `GetCommandTagName` of a plan's last statement that returns no rows
/// (a SELECT without a result is SELECT INTO).
fn command_tag(p: &SpiPlan) -> &'static str {
    match p.stmts.last() {
        Some(query::spi::SpiStmt::Planned { query, .. }) => match query.command_type {
            qn::CmdType::Insert => "INSERT",
            qn::CmdType::Update => "UPDATE",
            qn::CmdType::Delete => "DELETE",
            qn::CmdType::Merge => "MERGE",
            qn::CmdType::Select => "SELECT INTO",
        },
        Some(query::spi::SpiStmt::Utility(raw)) => match &raw.stmt {
            ast::Stmt::CreateTableAs(c) if !c.is_select_into => "CREATE TABLE AS",
            // ponytail: other utility statements get SELECT INTO's tag;
            // name them when CreateCommandTag is shared.
            _ => "SELECT INTO",
        },
        Some(query::spi::SpiStmt::Call { .. }) => "CALL",
        None => "SELECT INTO",
    }
}

fn is_select_into(sql: &str) -> bool {
    matches!(
        parser::raw_parser(sql, Default::default(), &mut Vec::new()).as_deref(),
        Ok([s]) if matches!(&s.stmt, ast::Stmt::Select(sel) if sel.into_clause.is_some())
    )
}

fn composite_not_supported() -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "composite values in PL/pgSQL expressions are not supported yet"
    )
}

/// The function's result row type for set and composite results.
fn result_columns(cat: &CatalogSnapshot, func: &Function) -> Option<Vec<(Oid, i32)>> {
    let p = cat.proc(func.fn_oid)?;
    let rt = func.fn_rettype;
    if let Some(t) = cat.typ(cat.base_type(rt)).filter(|t| t.typrelid != 0) {
        return Some(
            cat.columns(t.typrelid)
                .iter()
                .filter(|a| !a.attisdropped)
                .map(|a| (a.atttypid, a.atttypmod))
                .collect(),
        );
    }
    if rt != RECORD {
        return None;
    }
    let (Some(modes), Some(types)) = (&p.proargmodes, &p.proallargtypes) else {
        return None;
    };
    let outs: Vec<_> = modes
        .iter()
        .zip(types)
        .filter(|(m, _)| matches!(m, b'o' | b'b' | b't'))
        .map(|(_, &t)| (t, -1))
        .collect();
    (!outs.is_empty()).then_some(outs)
}

/// The PL/pgSQL parser hooks (`plpgsql_parser_setup`): names and `$n`
/// resolve to the function's datums as `PARAM_EXTERN` `dno + 1`.
struct Hooks<'e, 'f, 'a> {
    es: &'e Estate<'f, 'a>,
    ns: Option<usize>,
    params: RefCell<Vec<Dno>>,
}

impl Hooks<'_, '_, '_> {
    /// `make_datum_param`.
    fn param(&self, dno: Dno, location: i32) -> Result<qn::Expr> {
        self.params.borrow_mut().push(dno);
        let (t, m, coll) = self.es.datum_type_info(dno)?;
        Ok(qn::Expr::Param(qn::Param {
            paramkind: qn::ParamKind::Extern,
            paramid: dno + 1,
            paramtype: t,
            paramtypmod: m,
            paramcollid: coll,
            location: qn::Loc(location),
        }))
    }

    /// `resolve_column_ref`.
    fn resolve(
        &self,
        cx: &Cx,
        cref: &ast::ColumnRef,
        error_if_no_field: bool,
    ) -> Result<Option<qn::Expr>> {
        let f: Vec<Option<&str>> = cref
            .fields
            .iter()
            .map(|f| match f {
                ColumnField::String(s) => Some(s.as_str()),
                ColumnField::AStar => None,
            })
            .collect();
        let (name1, name2, name3, colname, nscalar, nwhole, nfield) = match f.as_slice() {
            [Some(a)] => (*a, None, None, None, 1, 1, 0),
            [Some(a), None] => (*a, Some("*"), None, None, 0, 1, 0),
            [Some(a), Some(b)] => (*a, Some(*b), None, Some(*b), 2, 2, 1),
            [Some(a), Some(b), None] => (*a, Some(*b), Some("*"), None, 0, 2, 0),
            [Some(a), Some(b), Some(c)] => (*a, Some(*b), Some(*c), Some(*c), 0, 0, 2),
            _ => return Ok(None),
        };
        let func = self.es.func;
        let Some((it, nnames)) = ns_lookup(&func.ns, self.ns, false, name1, name2, name3) else {
            return Ok(None);
        };
        match it.kind {
            NsKind::Var if nnames == nscalar => Ok(Some(self.param(it.itemno, cref.location)?)),
            NsKind::Rec => {
                if nnames == nwhole {
                    return Ok(Some(self.param(it.itemno, cref.location)?));
                }
                if nnames == nfield {
                    let colname = colname.unwrap_or("");
                    if let Some(i) = func.datums.iter().position(|d| {
                        matches!(d, nodes::Datum::RecField(r) if r.recparentno == it.itemno && r.fieldname == colname)
                    }) {
                        return Ok(Some(self.param(i, cref.location)?));
                    }
                    if error_if_no_field {
                        return Err(cx.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "field name \"%s\" is a reserved key word", colname
                            )
                            .hint("Use double quotes to quote it.", vec![]),
                            cref.location,
                        ));
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}

fn name_list(cref: &ast::ColumnRef) -> String {
    cref.fields
        .iter()
        .map(|f| match f {
            ColumnField::String(s) => s.as_str(),
            ColumnField::AStar => "*",
        })
        .collect::<Vec<_>>()
        .join(".")
}

impl ParamHooks for Hooks<'_, '_, '_> {
    fn enr(&self, name: &str) -> Option<Vec<(String, Oid, i32)>> {
        let e = self.es.enrs.iter().find(|e| e.0 == name)?;
        Some(e.1.clone())
    }

    fn pre_column_ref(&self, cx: &Cx, cref: &ast::ColumnRef) -> Result<Option<qn::Expr>> {
        if self.es.func.resolve_option == Resolve::Variable {
            return self.resolve(cx, cref, false);
        }
        Ok(None)
    }

    fn post_column_ref(
        &self,
        cx: &Cx,
        cref: &ast::ColumnRef,
        found: Option<&qn::Expr>,
    ) -> Result<Option<qn::Expr>> {
        let r = self.es.func.resolve_option;
        if r == Resolve::Variable || (r == Resolve::Column && found.is_some()) {
            return Ok(None);
        }
        let mine = self.resolve(cx, cref, found.is_none())?;
        if mine.is_some() && found.is_some() {
            return Err(cx.pos(
                error!(
                    sqlstate::AMBIGUOUS_COLUMN,
                    "column reference \"%s\" is ambiguous",
                    name_list(cref)
                )
                .detail(
                    "It could refer to either a PL/pgSQL variable or a table column.",
                    vec![],
                ),
                cref.location,
            ));
        }
        Ok(mine)
    }

    fn param_ref(&self, _cx: &Cx, number: i32, location: i32) -> Result<Option<qn::Expr>> {
        let name = format!("${number}");
        match ns_lookup(&self.es.func.ns, self.ns, false, &name, None, None) {
            Some((it, _)) => Ok(Some(self.param(it.itemno, location)?)),
            None => Ok(None),
        }
    }
}

/// EXECUTE ... USING: `$n` are the USING values of fixed types.
struct FixedParams {
    types: Vec<Oid>,
}

impl ParamHooks for FixedParams {
    fn post_column_ref(
        &self,
        _cx: &Cx,
        _cref: &ast::ColumnRef,
        _found: Option<&qn::Expr>,
    ) -> Result<Option<qn::Expr>> {
        Ok(None)
    }

    fn param_ref(&self, cx: &Cx, number: i32, location: i32) -> Result<Option<qn::Expr>> {
        if number < 1 || number as usize > self.types.len() {
            return Ok(None);
        }
        let t = self.types[number as usize - 1];
        let coll = cx.cat.typ(t).map_or(0, |t| t.typcollation);
        Ok(Some(qn::Expr::Param(qn::Param {
            paramkind: qn::ParamKind::Extern,
            paramid: number as usize,
            paramtype: t,
            paramtypmod: -1,
            paramcollid: coll,
            location: qn::Loc(location),
        })))
    }
}

#[allow(dead_code)]
fn unused() -> (Oid, bool) {
    (REFCURSOR, valid_sqlstate(""))
}
