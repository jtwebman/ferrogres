//! Running a compiled function (pl_exec.c): datum values, plans and
//! statements through the extension API ([`ext::Cx`]), every statement
//! type, exception blocks, and the error CONTEXT lines
//! (`plpgsql_exec_error_callback`).
//!
//! Context lines: the host adds SPI's line (`SQL statement "..."`, or an
//! error position becomes an internal one) where a statement runs; this
//! frame's line (`PL/pgSQL function f() line N at STMT`) comes from its
//! [`Frame`] on the Cx error context stack for what the Cx calls return
//! (errors and notices), and is added once to plpgsql's own errors when
//! they first reach an exception block or leave the function, from the
//! statement that was running (`err_stmt` is not reset on errors).

use crate::gram::{BOOL, Compiler, INT4, RECORD, REFCURSOR, TEXT, valid_sqlstate};
use crate::nodes::{self, *};
use crate::{VOID, add_context};
use errors::{Arg, Msg, PgError, Result, Severity, SqlState, args, error, sqlstate};
use ext::Oid;
use ext::lang::{Cursor, FetchDirection, Params, PlanKind};
use ext::{Column, Datum};
use parser::RawParseMode;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const UNKNOWN: Oid = 705;

/// A row of values.
pub type Row = Vec<Option<Datum>>;

/// A prepared expression (`expr->plan`).
pub struct CachedPlan {
    pub plan: ext::lang::Plan,
    /// The datums it reads, with the types they had when it was planned.
    pub params: Vec<(Dno, Oid)>,
    /// The transition tables it was planned against.
    pub enrs: Vec<EnrCols>,
}

/// A transition table visible to a trigger function: its name and
/// (column name, type, typmod) list.
pub type EnrCols = (String, Vec<(String, Oid, i32)>);

/// A finished statement (`SPI_tuptable`, `SPI_processed`).
pub struct Res {
    pub command: ext::Command,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub processed: u64,
}

fn res(r: ext::QueryResult) -> Res {
    Res {
        command: r.command,
        columns: r.columns,
        rows: r.rows,
        processed: r.processed,
    }
}

/// A record value: its columns and, unless NULL, its fields.
#[derive(Clone, Debug)]
pub struct RecVal {
    pub typid: Oid,
    pub cols: Rc<Vec<Column>>,
    pub values: Option<Row>,
    /// A named row type's descriptor as of when the variable got its
    /// first value (the expanded record's `er_tupdesc`), as an all-NULL
    /// record of it: its values are formed with it, so a later ALTER of
    /// the type shows on reading. (Its values are scratch for forming.)
    pub desc: Option<Rc<RefCell<ext::Record>>>,
    /// A trigger's OLD/NEW as the stored tuple (`TriggerData::old_row`)
    /// and the values it was made for: [`Exec::form_record`] gives it while
    /// the values are unchanged (the expanded record's flat `fvalue`).
    /// ponytail: once a field changes, dropped columns' values are lost
    /// (stock keeps them in dvalues).
    pub flat: Option<Rc<(Row, Datum)>>,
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

/// The statement a frame runs through the Cx now (`_SPI_error_callback`'s
/// line, for GET DIAGNOSTICS PG_CONTEXT).
enum Sql {
    None,
    Expr(ExprId),
    Text(String),
}

/// A call's error context state (`plpgsql_exec_error_callback`'s
/// `estate`): on the Cx error context stack while it runs, and on the
/// session's frame stack for GET DIAGNOSTICS PG_CONTEXT.
pub struct Frame {
    func: Rc<Function>,
    /// `err_stmt`: its line and type name.
    stmt: Cell<Option<(i32, &'static str)>>,
    /// `err_text`.
    text: Cell<Option<&'static str>>,
    /// `err_var`'s line.
    var_lineno: Cell<Option<i32>>,
    /// The error passing through now already has this frame's line.
    annotated: Cell<bool>,
    /// The callback leaves errors alone (the caller reads the value).
    mute: Cell<bool>,
    sql: RefCell<Sql>,
    /// A `SQL statement` line for this text goes (a FOR loop over a
    /// utility statement's rows: stock runs it at the first fetch, outside
    /// SPI's callback).
    strip: RefCell<Option<String>>,
}

impl Frame {
    /// `plpgsql_exec_error_callback`'s line.
    fn line(&self) -> Msg {
        let sig = Arg::from(&self.func.fn_signature);
        let stmt = self.stmt.get();
        let lineno = (self.var_lineno.get()).or(stmt.map(|s| s.0)).unwrap_or(0);
        if let Some(t) = self.text.get() {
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
        if let Some((_, name)) = stmt
            && lineno > 0
        {
            return Msg {
                id: "PL/pgSQL function %s line %d at %s",
                args: vec![sig, Arg::from(lineno), Arg::Msg(Msg::new(name))],
            };
        }
        Msg {
            id: "PL/pgSQL function %s",
            args: vec![sig],
        }
    }

    /// `_SPI_error_callback`'s line while a statement runs.
    fn sql_line(&self) -> Option<Msg> {
        match &*self.sql.borrow() {
            Sql::None => None,
            Sql::Expr(id) => {
                let e = &self.func.exprs[*id];
                Some(spi_context(e.mode, &e.query))
            }
            Sql::Text(s) => Some(spi_context(RawParseMode::Default, s)),
        }
    }

    /// The callback: an error or notice the Cx returns gets this frame's
    /// line.
    fn callback(&self, e: ext::Error) -> ext::Error {
        if self.mute.get() {
            return e;
        }
        let mut p = ext::host::host_error(e);
        if let Some(s) = self.strip.borrow().as_deref() {
            strip_sql_line(&mut p, s);
        }
        if p.severity >= Severity::Error {
            self.annotated.set(true);
        }
        ext::host::error(add_context(p, self.line()))
    }
}

/// Drop `e`'s last context line if it is `SQL statement "sql"`.
fn strip_sql_line(e: &mut PgError, sql: &str) {
    let is_it = |m: &Msg| {
        m.id == "SQL statement \"%s\"" && matches!(&m.args[..], [Arg::Str(s)] if s == sql)
    };
    match e.context.take() {
        Some(m) if is_it(&m) => {}
        Some(Msg { id: "%s\n%s", args }) if matches!(&args[..], [_, Arg::Msg(m)] if is_it(m)) => {
            e.context = args.into_iter().next().and_then(|a| match a {
                Arg::Msg(old) => Some(old),
                _ => None,
            });
        }
        c => e.context = c,
    }
}

struct Estate<'f> {
    func: &'f Function,
    /// The call as the extension API has it.
    cx: &'f dyn ext::Cx,
    frame: Rc<Frame>,
    /// The session's PL/pgSQL state.
    st: Rc<RefCell<crate::State>>,
    /// `estate->readonly_func`.
    read_only: bool,
    vals: Vec<Val>,
    retval: Option<Datum>,
    rettype: Oid,
    /// RETURN of a row (composite results).
    rettuple: Option<Row>,
    /// Its columns (checked against a trigger's table).
    rettuple_cols: Option<Vec<Column>>,
    /// Columns of a RETURN expression's row, whose types must match the
    /// result type's at function end.
    ret_expr_cols: Option<Vec<Column>>,
    /// A RETURN expression's composite value, deformed into `rettuple`
    /// once the function is done (`estate->retval`).
    /// With whether it is a record variable's (an expanded record).
    ret_datum: Option<(Datum, bool)>,
    tuple_rows: Vec<Row>,
    /// The result row type of a set or composite result.
    result_cols: Option<Vec<(Oid, i32)>>,
    /// The error being handled (GET STACKED DIAGNOSTICS, RAISE;).
    cur_error: Option<PgError>,
    eval_processed: u64,
    exitlabel: Option<String>,
    /// Cursor variables OPEN gave a generated portal name.
    unnamed_bound: Vec<Dno>,
    /// `plpgsql.extra_errors` / `plpgsql.extra_warnings` as of the call's
    /// first extra check.
    xchecks: std::cell::OnceCell<(u8, u8)>,
    /// The USING values of the last EXECUTE (`format_preparedparamsdata`).
    dyn_params: Vec<(Option<Datum>, Oid)>,
    /// `estate->atomic`: false only for a top-level CALL or DO (and what
    /// they call), which may COMMIT and ROLLBACK.
    atomic: bool,
    /// `SPI_register_trigger_data`: the trigger's transition tables.
    enrs: Vec<EnrCols>,
}

impl<'f> Estate<'f> {
    fn new(func: &'f Rc<Function>, cx: &'f dyn ext::Cx) -> Result<Self> {
        Ok(Estate {
            func,
            cx,
            frame: Rc::new(Frame {
                func: func.clone(),
                stmt: Cell::new(None),
                text: Cell::new(None),
                var_lineno: Cell::new(None),
                annotated: Cell::new(false),
                mute: Cell::new(false),
                sql: RefCell::new(Sql::None),
                strip: RefCell::new(None),
            }),
            st: crate::state(cx)?,
            read_only: func.fn_readonly,
            vals: Vec::new(),
            retval: None,
            rettype: 0,
            rettuple: None,
            rettuple_cols: None,
            ret_expr_cols: None,
            ret_datum: None,
            tuple_rows: Vec::new(),
            result_cols: None,
            cur_error: None,
            eval_processed: 0,
            exitlabel: None,
            unnamed_bound: Vec::new(),
            xchecks: Default::default(),
            dyn_params: Vec::new(),
            atomic: cx.atomic(),
            enrs: Vec::new(),
        })
    }

    /// Run `f` with this frame on the error context stacks; its error
    /// gets this frame's line.
    fn framed<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let depth = {
            let mut st = self.st.borrow_mut();
            st.ctx_stack.push(self.frame.clone());
            st.ctx_stack.len() - 1
        };
        // (popped however this ends, a panic included)
        let _pop = PopFrames(self.st.clone(), depth);
        let frame = self.frame.clone();
        let c = (self.cx).push_error_context(Rc::new(move |e| frame.callback(e)));
        let r = f(self);
        self.cx.pop_error_context(c);
        r.map_err(|e| self.annotate(e))
    }
}

/// Drops the session's frames from depth `.1` on.
struct PopFrames(Rc<RefCell<crate::State>>, usize);

impl Drop for PopFrames {
    fn drop(&mut self) {
        if let Ok(mut st) = self.0.try_borrow_mut() {
            st.ctx_stack.truncate(self.1);
        }
    }
}

/// `expr_simple_in_use` while it lives.
struct InUse<'e>(&'e Cell<bool>);

impl<'e> InUse<'e> {
    fn set(c: &'e Cell<bool>) -> Self {
        c.set(true);
        InUse(c)
    }
}

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// `plpgsql_exec_function` (and the inline handler's run).
pub fn exec_function<'f>(
    func: &'f Rc<Function>,
    cx: &'f dyn ext::Cx,
    args: Row,
) -> Result<ext::lang::Return> {
    Estate::new(func, cx)?.framed(|es| es.run(args))
}

/// `plpgsql_exec_trigger`: the row to use instead of the one the
/// trigger fired for (`None`: NULL, skip it).
pub fn exec_trigger<'f>(
    func: &'f Rc<Function>,
    cx: &'f dyn ext::Cx,
    t: &ext::TriggerData,
) -> Result<Option<Row>> {
    Estate::new(func, cx)?.framed(|es| es.run_trigger(t))
}

/// `plpgsql_exec_event_trigger`.
pub fn exec_event_trigger<'f>(
    func: &'f Rc<Function>,
    cx: &'f dyn ext::Cx,
    event: &str,
    tag: &str,
) -> Result<()> {
    Estate::new(func, cx)?.framed(|es| es.run_event_trigger(event, tag))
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
    Datum::from_bytes(s.as_bytes())
}

/// A text datum's string (`TextDatumGetCString`).
fn text_out(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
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

/// `_SPI_error_callback` for an error plpgsql raises where stock has
/// SPI's callback set.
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

/// The parse mode as the extension API has it.
fn parse_mode(m: RawParseMode) -> ext::lang::ParseMode {
    use ext::lang::ParseMode as M;
    match m {
        RawParseMode::PlpgsqlExpr => M::Expr,
        RawParseMode::PlpgsqlAssign1 => M::Assign1,
        RawParseMode::PlpgsqlAssign2 => M::Assign2,
        RawParseMode::PlpgsqlAssign3 => M::Assign3,
        _ => M::Default,
    }
}

impl<'f> Estate<'f> {
    // ---- context ----

    /// `plpgsql_exec_error_callback`'s line.
    fn context_line(&self) -> Msg {
        self.frame.line()
    }

    /// Give a passing error this frame's line, once.
    fn annotate(&mut self, e: PgError) -> PgError {
        if self.frame.annotated.replace(true) {
            return e;
        }
        add_context(e, self.context_line())
    }

    /// Run `f`, a Cx call running statement `sql` (GET DIAGNOSTICS
    /// PG_CONTEXT below sees its line), then take up the catalogs it left.
    fn in_stmt<R>(&mut self, sql: Sql, f: impl FnOnce(&Self) -> ext::Result<R>) -> Result<R> {
        let saved = self.frame.sql.replace(sql);
        let r = f(self);
        *self.frame.sql.borrow_mut() = saved;
        r.map_err(crate::pg)
    }

    /// The function's result row type for set and composite results.
    fn result_columns(&self) -> Option<Vec<(Oid, i32)>> {
        let rt = self.func.fn_rettype;
        if self.named_rowtype(rt).is_some() {
            let atts = self.cx.type_columns(rt).ok()?;
            let cols = atts.into_iter().filter(|a| !a.dropped);
            return Some(cols.map(|a| (a.typid, a.typmod)).collect());
        }
        if rt != RECORD {
            return None;
        }
        let a = self.frame.annotated.get();
        let p = self.cx.proc(self.func.fn_oid);
        self.frame.annotated.set(a);
        let outs: Vec<_> = p.ok()?.outputs().map(|a| (a.typid, -1)).collect();
        (!outs.is_empty()).then_some(outs)
    }

    /// `typ`'s `pg_type` row (`None`: no such type).
    fn typ(&self, typ: Oid) -> Option<ext::lang::TypeInfo> {
        let a = self.frame.annotated.get();
        let t = self.cx.type_info(typ).ok();
        self.frame.annotated.set(a);
        t
    }

    /// `getBaseType`.
    fn base_type(&self, typ: Oid) -> Oid {
        self.typ(typ).map_or(typ, |t| t.base)
    }

    /// `typ`'s base type if that is a named composite type.
    fn named_rowtype(&self, typ: Oid) -> Option<Oid> {
        let t = self.typ(typ)?;
        let relid = if t.base == typ {
            t.relid
        } else {
            self.typ(t.base)?.relid
        };
        (relid != 0).then_some(t.base)
    }

    /// A Cx call whose error is dropped (cleaning up after another): the
    /// frame's state stays as it was.
    fn quietly<R>(&self, f: impl FnOnce() -> ext::Result<R>) {
        let a = self.frame.annotated.get();
        let _ = f();
        self.frame.annotated.set(a);
    }

    /// Datum `id - 1`'s value for [`Params::Fetch`] (`plpgsql_param_fetch`).
    fn fetch_param(&self, id: usize) -> ext::Result<Option<Datum>> {
        self.datum_value(id - 1).map_err(ext::host::error)
    }

    /// The level an extra check `bit` reports at: ERROR, WARNING or off.
    fn xcheck(&self, bit: u8) -> Option<Severity> {
        let &(errors, warnings) = self.xchecks.get_or_init(|| {
            let o = crate::comp::Options::from_cx(self.cx);
            (o.extra_errors, o.extra_warnings)
        });
        if errors & bit != 0 {
            Some(Severity::Error)
        } else if warnings & bit != 0 {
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
        // (the Cx adds this frame's line)
        self.cx.notice(ext::host::error(e));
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
        for d in &func.datums {
            let v = match d {
                nodes::Datum::Var(v) => Val::Scalar {
                    value: None,
                    typ: v.datatype.typoid,
                    typmod: v.datatype.atttypmod,
                    coll: v.datatype.collation,
                },
                nodes::Datum::Rec(r) => Val::Rec(self.empty_rec(r.rectypeid)),
                _ => Val::None,
            };
            self.vals.push(v);
        }
    }

    fn run(&mut self, args: Row) -> Result<ext::lang::Return> {
        use ext::lang::Return;
        let func = self.func;
        self.frame
            .text
            .set(Some("during initialization of execution state"));
        self.init_datums();
        self.result_cols = self.result_columns();
        self.frame
            .text
            .set(Some("while storing call arguments into local variables"));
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
        self.frame.text.set(Some("during function entry"));
        self.set_found(false);
        self.frame.text.set(None);
        let rc = self.exec_toplevel_block()?;
        if rc != Rc_::Return {
            self.frame.text.set(None);
            self.frame.stmt.set(None);
            return Err(error!(
                sqlstate::S_R_E_FUNCTION_EXECUTED_NO_RETURN_STATEMENT,
                "control reached end of function without RETURN"
            ));
        }
        self.frame
            .text
            .set(Some("while casting return value to function's return type"));
        self.finish_ret_datum(false)?;
        if let Some(cols) = self.ret_expr_cols.take() {
            self.check_row_types(&cols)?;
        }
        if func.fn_retset {
            let rows = std::mem::take(&mut self.tuple_rows);
            return Ok(Return::Set(Box::new(rows.into_iter().map(Ok))));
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
                    flat: None,
                })?,
                None => None,
            };
            return Ok(Return::Value(v));
        }
        if func.fn_retistuple {
            let n = self.result_cols.as_ref().map_or(0, Vec::len);
            let row = self.rettuple.take().unwrap_or_else(|| vec![None; n]);
            return Ok(Return::Row(row));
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
        self.frame.text.set(Some("during function exit"));
        Ok(Return::Value(v))
    }

    fn run_event_trigger(&mut self, event: &str, tag: &str) -> Result<()> {
        self.frame
            .text
            .set(Some("during initialization of execution state"));
        self.init_datums();
        for (&dno, s) in self.func.trig_varnos.iter().zip([event, tag]) {
            if let Val::Scalar { value, .. } = &mut self.vals[dno] {
                *value = Some(text_datum(s));
            }
        }
        self.frame.text.set(Some("during function entry"));
        self.set_found(false);
        self.frame.text.set(None);
        if self.exec_toplevel_block()? != Rc_::Return {
            self.frame.text.set(None);
            self.frame.stmt.set(None);
            return Err(error!(
                sqlstate::S_R_E_FUNCTION_EXECUTED_NO_RETURN_STATEMENT,
                "control reached end of trigger procedure without RETURN"
            ));
        }
        self.frame.text.set(Some("during function exit"));
        Ok(())
    }

    fn run_trigger(&mut self, t: &ext::TriggerData) -> Result<Option<Row>> {
        let func = self.func;
        self.frame
            .text
            .set(Some("during initialization of execution state"));
        self.init_datums();
        let ev = t.event;
        let row_level = t.for_row();
        for n in [t.old_table, t.new_table].into_iter().flatten() {
            let cols = t
                .columns
                .iter()
                .map(|c| (c.name.clone(), c.typid, c.typmod));
            self.enrs.push((n.to_string(), cols.collect()));
        }
        let cols = Rc::new(t.columns.to_vec());
        let rec = |values: Option<Row>, flat: Option<Datum>| {
            let values = values.filter(|_| row_level);
            Val::Rec(Some(RecVal {
                typid: t.rowtype,
                cols: cols.clone(),
                flat: values.clone().zip(flat).map(Rc::new),
                values,
                desc: None,
            }))
        };
        let v = &func.trig_varnos;
        self.vals[v[0]] = rec(t.new.clone(), t.new_row.clone());
        self.vals[v[1]] = rec(t.old.clone(), t.old_row.clone());
        let name = |s: &str| Some(Datum::from_name(s));
        let txt = |s: &str| Some(text_datum(s));
        let argv = (!t.args.is_empty()).then(|| {
            let items = t.args.iter().map(|a| Some(text_datum(a))).collect();
            // TG_ARGV is zero-based
            let mut a = ext::array::Array::from_items(TEXT, items);
            a.lbounds = vec![0];
            a.encode(&ext::array::TEXT)
        });
        let values = [
            name(t.name),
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
            Some(Datum::from_oid(t.relid)),
            name(t.relname),
            name(t.relname),
            name(t.schema),
            Some(Datum::from_i32(t.args.len() as i32)),
            argv,
        ];
        for (&dno, val) in v[2..].iter().zip(values) {
            if let Val::Scalar { value, .. } = &mut self.vals[dno] {
                *value = val;
            }
        }
        self.frame.text.set(Some("during function entry"));
        self.set_found(false);
        self.frame.text.set(None);
        let rc = self.exec_toplevel_block()?;
        if rc != Rc_::Return {
            self.frame.text.set(None);
            self.frame.stmt.set(None);
            return Err(error!(
                sqlstate::S_R_E_FUNCTION_EXECUTED_NO_RETURN_STATEMENT,
                "control reached end of trigger procedure without RETURN"
            ));
        }
        self.frame.text.set(Some("during function exit"));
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
        for (i, want) in t.columns.iter().enumerate() {
            let Some(g) = got.get(i) else { break };
            if g.typid != want.typid || (g.typmod != want.typmod && want.typmod >= 0) {
                return Err(error!(sqlstate::DATATYPE_MISMATCH, "%s", msg).detail(
                    "Returned type %s does not match expected type %s in column \"%s\" (position %d).",
                    args![
                        self.cx.format_type(g.typid, g.typmod),
                        self.cx.format_type(want.typid, want.typmod),
                        want.name.as_str(),
                        i as i32 + 1
                    ],
                ));
            }
        }
        if got.len() != t.columns.len() {
            return Err(error!(sqlstate::DATATYPE_MISMATCH, "%s", msg).detail(
                "Number of returned columns (%d) does not match expected column count (%d).",
                args![got.len() as i32, t.columns.len() as i32],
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
        let callers =
            er && (trigger || ext::record_type(&d).map(|t| t.0) == Some(self.func.fn_rettype));
        self.frame.mute.set(callers);
        let r = self.datum_row(&d);
        self.frame.mute.set(false);
        let (cols, row) = match r {
            Err(e) if callers => {
                self.frame.annotated.set(true);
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
    fn empty_rec(&self, typid: Oid) -> Option<RecVal> {
        if typid == RECORD {
            return None;
        }
        let a = self.frame.annotated.get();
        let atts = self.cx.type_columns(typid).unwrap_or_default();
        self.frame.annotated.set(a);
        let cols = (atts.into_iter())
            .filter(|a| !a.dropped)
            .map(|a| Column {
                name: a.name,
                typid: a.typid,
                typmod: a.typmod,
            })
            .collect();
        Some(RecVal {
            typid,
            cols: Rc::new(cols),
            values: None,
            desc: None,
            flat: None,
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
        self.frame.stmt.set(None);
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
        (self.cx.cast(v, from, fromtypmod, to, totypmod)).map_err(crate::pg)
    }

    /// `typ`'s `pg_type` row.
    fn type_info(&self, typ: Oid) -> Result<ext::lang::TypeInfo> {
        self.cx.type_info(typ).map_err(crate::pg)
    }

    /// `convert_value_to_string`.
    fn to_text(&self, v: &Datum, typ: Oid) -> Result<String> {
        self.cx.type_output(typ, v).map_err(crate::pg)
    }

    /// Datum `dno`'s type (0: none), without the lookups of
    /// [`Self::datum_type_info`] (a plan's parameter check).
    fn datum_type(&self, dno: Dno) -> Oid {
        match &self.func.datums[dno] {
            nodes::Datum::RecField(f) => self.recfield(f).map_or(0, |(_, c)| c.typid),
            _ => self.datum_type_info(dno).map_or(0, |t| t.0),
        }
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
                // (ext::Column has none); add it when a record carries collations
                let coll = self.typ(c.typid).map_or(0, |t| t.collation);
                Ok((c.typid, c.typmod, coll))
            }
            _ => Ok((RECORD, -1, 0)),
        }
    }

    /// The record of field `f` and the field's column.
    fn recfield(&self, f: &RecField) -> Result<(usize, Column)> {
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

    /// A record's value as a composite datum (`expanded_record_get_tuple`):
    /// formed with the record's own descriptor, else the type's now (a
    /// named type) or its columns (`record`).
    fn form_record(&self, r: &RecVal) -> Result<Option<Datum>> {
        if let (Some(f), Some(v)) = (&r.flat, &r.values)
            && f.0 == *v
        {
            return Ok(Some(f.1.clone()));
        }
        let values = r.values.as_deref().unwrap_or_default();
        let fill = |rec: &mut ext::Record| {
            // dropped columns stay NULL
            let mut it = values.iter();
            for (c, v) in rec.columns.iter().zip(&mut rec.values) {
                if c.typid != 0 {
                    *v = it.next().cloned().flatten();
                }
            }
        };
        let mut rec = match &r.desc {
            Some(d) => {
                let mut rec = d.borrow_mut();
                fill(&mut rec);
                return self.cx.form(&rec).map(Some).map_err(crate::pg);
            }
            None if r.typid != RECORD && self.typ(r.typid).is_some_and(|t| t.relid != 0) => {
                self.cx.null_record(r.typid).map_err(crate::pg)?
            }
            None => (self.cx.anonymous_record((*r.cols).clone())).map_err(crate::pg)?,
        };
        fill(&mut rec);
        self.cx.form(&rec).map(Some).map_err(crate::pg)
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
                let v = self.cast(v, typ, typmod, c.typid, c.typmod)?;
                // instantiate_empty_record_variable: the type as it is now
                let desc = match &self.vals[f.recparentno] {
                    Val::Rec(Some(r))
                        if r.desc.is_none()
                            && r.typid != RECORD
                            && self.named_rowtype(r.typid).is_some() =>
                    {
                        let rec = self.cx.null_record(r.typid).map_err(crate::pg)?;
                        Some(Rc::new(RefCell::new(rec)))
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
                    let base = self.base_type(typ);
                    if base != RECORD && self.typ(base).is_none_or(|t| t.typtype != b'c') {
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
        let rec = self.cx.null_record(typid).map_err(crate::pg)?;
        let cols = rec.columns.iter().filter(|c| c.typid != 0).cloned();
        Ok(RecVal {
            typid,
            cols: Rc::new(cols.collect()),
            values: None,
            desc: Some(Rc::new(RefCell::new(rec))),
            flat: None,
        })
    }

    /// The type of the expanded record a variable declared `rectypeid`
    /// holds for a value of named row type `t` (`er_decltypeid`), if it
    /// takes one as it is.
    fn er_type(&self, rectypeid: Oid, t: Oid) -> Option<Oid> {
        if rectypeid == RECORD {
            Some(t)
        } else {
            (self.base_type(rectypeid) == t).then_some(rectypeid)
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
        let Some((t, _)) = ext::record_type(d) else {
            return Ok(false);
        };
        let named = self.typ(t).is_some_and(|x| x.relid != 0);
        let Some(et) = self.er_type(rectypeid, t).filter(|_| named) else {
            return Ok(false);
        };
        let mut er = self.er_for(target, et)?;
        let desc = er.desc.clone().unwrap();
        let desc = desc.borrow();
        let vals = self.cx.deform_like(d, &desc).map_err(crate::pg)?;
        let vals = desc.columns.iter().zip(vals);
        er.values = Some(vals.filter(|(c, _)| c.typid != 0).map(|(_, v)| v).collect());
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
        let Some(et) = self.er_type(rectypeid, self.base_type(s.typid)) else {
            return Ok(false);
        };
        let mut er = self.er_for(target, et)?;
        let dd = er.desc.clone().unwrap();
        if !self.cx.records_compatible(&sd.borrow(), &dd.borrow()) {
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
    fn datum_row(&self, d: &Datum) -> Result<(Vec<Column>, Row)> {
        let rec = self.cx.deform(d).map_err(crate::pg)?;
        let fields = rec.columns.into_iter().zip(rec.values);
        Ok(fields.filter(|(c, _)| c.typid != 0).unzip())
    }

    /// `exec_move_row`: assign a row (columns `cols`, or none: all NULL)
    /// to a record or row variable.
    fn move_row(&mut self, target: Dno, cols: &[Column], row: Option<&Row>) -> Result<()> {
        let func = self.func;
        match &func.datums[target] {
            nodes::Datum::Row(r) => {
                if !cols.is_empty() {
                    self.check_multi_assign(cols.len(), r.varnos.len())?;
                }
                for (i, &v) in r.varnos.iter().enumerate() {
                    let (val, t, m) = match (row, cols.get(i)) {
                        (Some(row), Some(c)) => (row.get(i).cloned().flatten(), c.typid, c.typmod),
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
                            flat: None,
                        })
                    });
                    return Ok(());
                }
                let mut rv = match &self.vals[target] {
                    Val::Rec(Some(r)) if r.desc.is_some() || row.is_none() => r.clone(),
                    cur => match (cur, self.named_rowtype(rec.rectypeid).is_some()) {
                        (Val::Rec(Some(r)), false) => r.clone(),
                        // make_expanded_record_for_rec: the type as it is now
                        (_, true) if row.is_some() => self.new_er(rec.rectypeid)?,
                        _ => self.empty_rec(rec.rectypeid).unwrap(),
                    },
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
                                Some(sc) => (row.get(i).cloned().flatten(), sc.typid, sc.typmod),
                                None => (None, UNKNOWN, -1),
                            };
                            out.push(self.cast(v, t, m, c.typid, c.typmod)?);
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
    fn row_of(&self, dno: Dno) -> Result<(Vec<Column>, Option<Row>)> {
        match (&self.func.datums[dno], &self.vals[dno]) {
            (nodes::Datum::Row(r), _) => {
                let mut cols = Vec::new();
                let mut vals = Vec::new();
                for (i, &v) in r.varnos.iter().enumerate() {
                    let (t, m, _) = self.datum_type_info(v)?;
                    cols.push(Column {
                        name: r.fieldnames[i].clone(),
                        typid: t,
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

    /// `exec_prepare_plan`: the expression's plan, made if there is none
    /// or a parameter's type changed (the host plans it again when the
    /// catalogs it used change).
    fn plan(&mut self, id: ExprId) -> Result<Rc<CachedPlan>> {
        self.plan_opts(id, 0)
    }

    /// [`Self::plan`] with `cursor_options` (`exec_prepare_plan`'s: a
    /// cursor's query is planned with `CURSOR_OPT_FAST_PLAN`).
    fn plan_opts(&mut self, id: ExprId, cursor_options: i32) -> Result<Rc<CachedPlan>> {
        let func = self.func;
        let e = &func.exprs[id];
        let cached = e.plan.borrow().clone();
        if let Some(p) = cached
            && p.enrs == self.enrs
            && p.params.iter().all(|&(d, t)| self.datum_type(d) == t)
        {
            return Ok(p);
        }
        let names = Rc::new(Names {
            func: Rc::downgrade(&self.frame.func),
            ns: e.ns,
            types: (0..func.datums.len())
                .map(|d| self.datum_type_info(d))
                .collect(),
            enrs: self.enrs.clone(),
        });
        let mode = parse_mode(e.mode);
        let plan = self.in_stmt(Sql::Expr(id), |s| {
            s.cx.prepare_with(&e.query, mode, names, cursor_options)
        })?;
        let params = (plan.types.iter().enumerate())
            .filter(|&(_, &t)| t != 0)
            .map(|(i, &t)| (i, t))
            .collect();
        let p = Rc::new(CachedPlan {
            plan,
            params,
            enrs: self.enrs.clone(),
        });
        *e.plan.borrow_mut() = Some(p.clone());
        Ok(p)
    }

    /// `id`'s plan, refusing transaction commands.
    fn stmt_plan(&mut self, id: ExprId) -> Result<Rc<CachedPlan>> {
        let p = self.plan(id)?;
        if p.plan.kind == PlanKind::Transaction {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "unsupported transaction command in PL/pgSQL"
            ));
        }
        Ok(p)
    }

    /// Run plan `p` of `id` (`SPI_execute_plan_with_paramlist`).
    fn exec_plan(&mut self, id: ExprId, p: &CachedPlan, limit: u64) -> Result<Res> {
        self.in_stmt(Sql::Expr(id), |s| {
            let fetch = |i| s.fetch_param(i);
            (s.cx).execute_plan(&p.plan, Params::Fetch(&fetch), s.read_only, limit)
        })
        .map(res)
    }

    /// Run expression or statement `id`.
    fn run_expr(&mut self, id: ExprId, limit: u64) -> Result<Res> {
        let p = self.stmt_plan(id)?;
        self.exec_plan(id, &p, limit)
    }

    /// `exec_eval_expr`: a single value, its type and typmod.
    fn eval_expr(&mut self, id: ExprId) -> Result<(Option<Datum>, Oid, i32)> {
        let p = self.stmt_plan(id)?;
        let e = &self.func.exprs[id];
        // A simple expression already being evaluated up the stack
        // (recursion) runs through SPI (exec_eval_simple_expr).
        if p.plan.simple && !e.simple_in_use.get() {
            let (t, m) = (p.plan.columns.as_deref())
                .and_then(<[_]>::first)
                .map_or((0, -1), |c| (c.typid, c.typmod));
            // (stock folds one without variables while planning, in SPI)
            let sql = match p.params.is_empty() {
                true => Sql::Expr(id),
                false => Sql::None,
            };
            let _in_use = InUse::set(&e.simple_in_use);
            let v = self.in_stmt(sql, |s| {
                let fetch = |i| s.fetch_param(i);
                (s.cx).eval_simple(&p.plan, Params::Fetch(&fetch), s.read_only)
            });
            return Ok((v?, t, m));
        }
        let r = self.exec_plan(id, &p, 0)?;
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
        if r.command != ext::Command::Select {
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
        let (t, m) = (r.columns[0].typid, r.columns[0].typmod);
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
        let save = self.frame.stmt.replace(Some((s.lineno, s.typename())));
        self.cx.check_for_interrupts().map_err(crate::pg)?;
        let rc = match &s.kind {
            StmtKind::Block(b) => self.exec_block(b, s.lineno)?,
            StmtKind::Assign { varno, expr } => {
                self.assign_expr(*varno, *expr)?;
                Rc_::Ok
            }
            StmtKind::Perform { expr } => {
                let r = self.run_expr(*expr, 0)?;
                self.set_found(r.processed != 0);
                self.eval_processed = r.processed;
                Rc_::Ok
            }
            StmtKind::Call { expr, is_call } => {
                let targets = if *is_call {
                    self.call_targets(*expr)?
                } else {
                    Vec::new()
                };
                let r = self.run_expr(*expr, 0)?;
                if let Some(row) = r.rows.first() {
                    for (i, &d) in targets.iter().enumerate() {
                        let c = &r.columns[i];
                        self.assign_value(d, row.get(i).cloned().flatten(), c.typid, c.typmod)?;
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
            } => self.exec_fors(label.as_deref(), *var, *query, body)?,
            StmtKind::DynForS {
                label,
                var,
                query,
                params,
                body,
            } => self.exec_dynfors(label.as_deref(), *var, *query, params, body)?,
            StmtKind::ForC {
                label,
                var,
                curvar,
                argquery,
                body,
            } => {
                let name = self.open_cursor(*curvar, *argquery, None, None, &[], 0)?;
                let c = Cursor { name };
                let rc = self.for_cursor(label.as_deref(), *var, &c, false, body)?;
                // The loop closes the cursor; a bound unnamed cursor's
                // variable goes back to NULL.
                self.in_stmt(Sql::None, |s| s.cx.cursor_close(c))?;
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
                let check = crate::guc_bool(self.cx, "plpgsql.check_asserts", true);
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
                self.in_stmt(Sql::None, |s| s.cx.cursor_close(Cursor { name }))?;
                Rc_::Ok
            }
            StmtKind::Commit { chain } | StmtKind::Rollback { chain } => {
                self.exec_end_xact(matches!(&s.kind, StmtKind::Commit { .. }), *chain)?;
                Rc_::Ok
            }
        };
        self.frame.stmt.set(save);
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
        // (HoldPinnedPortals: the FOR loops' cursors run to their end)
        self.in_stmt(Sql::None, |s| s.cx.end_transaction(commit, chain))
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
        self.frame
            .text
            .set(Some("during statement block local variable initialization"));
        for &n in &b.initvarnos {
            self.frame.var_lineno.set(Some(match &func.datums[n] {
                nodes::Datum::Var(v) => v.lineno,
                nodes::Datum::Rec(r) => r.lineno,
                _ => 0,
            }));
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
                        .typ(v.datatype.typoid)
                        .is_some_and(|t| t.typtype == b'd')
                    {
                        // the NULL meets the domain's NOT NULL
                        self.assign_value(n, None, 705, -1)?;
                    }
                }
                nodes::Datum::Rec(r) => {
                    self.vals[n] = Val::Rec(self.empty_rec(r.rectypeid));
                    if let Some(d) = r.default_val {
                        self.assign_expr(n, d)?;
                    }
                }
                _ => {}
            }
        }
        self.frame.var_lineno.set(None);
        let rc = match &b.exceptions {
            None => {
                self.frame.text.set(None);
                self.exec_stmts(&b.body)?
            }
            Some(ex) => {
                self.frame.text.set(Some("during statement block entry"));
                // The block runs in a subtransaction, rolled back on error.
                let sub = self.in_stmt(Sql::None, |s| s.cx.begin_subxact())?;
                self.frame.text.set(None);
                match self.exec_stmts(&b.body) {
                    Ok(rc) => {
                        self.frame.text.set(Some("during statement block exit"));
                        self.in_stmt(Sql::None, |s| s.cx.commit_subxact(sub))?;
                        rc
                    }
                    Err(e) => {
                        let mut e = self.annotate(e);
                        self.frame.text.set(Some("during exception cleanup"));
                        self.in_stmt(Sql::None, |s| s.cx.rollback_subxact(sub))?;
                        let Some(handler) = ex
                            .exc_list
                            .iter()
                            .find(|h| matches_conditions(e.code, &h.conditions))
                        else {
                            return Err(e);
                        };
                        self.frame.annotated.set(false);
                        if e.code == sqlstate::QUERY_CANCELED && self.cx.cancel_caught() {
                            e.message = Msg::new("canceling statement due to statement timeout");
                        }
                        let state = String::from_utf8_lossy(&e.code.0).into_owned();
                        let msg = e.message.render();
                        if let Val::Scalar { value, .. } = &mut self.vals[ex.sqlstate_varno] {
                            *value = Some(text_datum(&state));
                        }
                        if let Val::Scalar { value, .. } = &mut self.vals[ex.sqlerrm_varno] {
                            *value = Some(text_datum(&msg));
                        }
                        let saved = self.cur_error.replace(e);
                        self.frame.text.set(None);
                        let rc = self.exec_stmts(&handler.action);
                        self.cur_error = saved;
                        rc?
                    }
                }
            }
        };
        self.frame.text.set(None);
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
            let coll = self.typ(typ).map_or(0, |t| t.collation);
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

    /// `exec_stmt_fors`: the query's rows through an implicit cursor.
    fn exec_fors(
        &mut self,
        label: Option<&str>,
        var: Dno,
        query: ExprId,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        let p = self.plan(query)?;
        if is_util_select(&p.plan) {
            let q = self.func.exprs[query].query.clone();
            let r = self.util_rows(q, |s| s.exec_plan(query, &p, 0))?;
            return self.for_rows(label, var, &mut Src::Rows(Some(r)), body);
        }
        // (exec_run_select: CURSOR_OPT_NO_SCROLL)
        let c = self.in_stmt(Sql::Expr(query), |s| {
            let fetch = |i| s.fetch_param(i);
            (s.cx).cursor_open(
                &p.plan,
                Params::Fetch(&fetch),
                s.read_only,
                None,
                Some(false),
            )
        })?;
        let rc = self.for_cursor(label, var, &c, true, body)?;
        self.in_stmt(Sql::None, |s| s.cx.cursor_close(c))?;
        Ok(rc)
    }

    /// `exec_stmt_dynfors`: EXECUTE's rows through an implicit cursor
    /// (`SPI_cursor_parse_open`).
    fn exec_dynfors(
        &mut self,
        label: Option<&str>,
        var: Dno,
        query: ExprId,
        params: &[ExprId],
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        let (sql, vals, types) = self.dyn_query(query, params)?;
        let plan = self.in_stmt(Sql::Text(sql.clone()), |s| s.cx.prepare(&sql, &types))?;
        if is_util_select(&plan) {
            let r = self.util_rows(sql.clone(), |s| {
                s.in_stmt(Sql::Text(sql.clone()), |s| {
                    (s.cx).execute_plan(&plan, Params::Values(&vals), s.read_only, 0)
                })
                .map(res)
            })?;
            return self.for_rows(label, var, &mut Src::Rows(Some(r)), body);
        }
        let c = self.in_stmt(Sql::Text(sql), |s| {
            (s.cx).cursor_open(&plan, Params::Values(&vals), s.read_only, None, None)
        })?;
        let rc = self.for_cursor(label, var, &c, true, body)?;
        self.in_stmt(Sql::None, |s| s.cx.cursor_close(c))?;
        Ok(rc)
    }

    /// Run a utility statement that returns rows (EXPLAIN, SHOW, FETCH)
    /// for a FOR loop: stock runs it at the loop's first fetch, so its
    /// errors and notices get no `SQL statement` line.
    // ponytail: run whole here (the host's cursors take plannable queries
    // only), so the loop sees no rows before an error
    fn util_rows(&mut self, sql: String, f: impl FnOnce(&mut Self) -> Result<Res>) -> Result<Res> {
        *self.frame.strip.borrow_mut() = Some(sql);
        let r = f(self);
        *self.frame.strip.borrow_mut() = None;
        r
    }

    /// `exec_for_query` over cursor `c`, pinned meanwhile (a COMMIT in
    /// the body holds it; closed if the loop fails): first 10 rows then
    /// 50 at a time with `prefetch` in an atomic call, else one by one.
    fn for_cursor(
        &mut self,
        label: Option<&str>,
        var: Dno,
        c: &Cursor,
        prefetch: bool,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        self.in_stmt(Sql::None, |s| s.cx.cursor_pin(c, true))?;
        let mut src = Src::Cursor(c, prefetch && self.atomic);
        let r = self.for_rows(label, var, &mut src, body);
        if r.is_err() {
            self.quietly(|| self.cx.cursor_pin(c, false));
            let name = c.name.clone();
            self.quietly(|| self.cx.cursor_close(Cursor { name }));
            return r;
        }
        self.in_stmt(Sql::None, |s| s.cx.cursor_pin(c, false))?;
        r
    }

    /// The next rows of a FOR loop (`first`: its first fetch).
    fn next_rows(&mut self, src: &mut Src, first: bool) -> Result<(Vec<Column>, Vec<Row>)> {
        match src {
            Src::Cursor(c, prefetch) => {
                let n = match (*prefetch, first) {
                    (false, _) => 1,
                    (true, true) => 10,
                    (true, false) => 50,
                };
                let r = self.in_stmt(Sql::None, |s| {
                    s.cx.cursor_fetch(c, FetchDirection::Forward, n)
                })?;
                Ok((r.columns, r.rows))
            }
            Src::Rows(r) => Ok(r.take().map_or((vec![], vec![]), |r| (r.columns, r.rows))),
        }
    }

    /// `exec_for_query`'s loop.
    fn for_rows(
        &mut self,
        label: Option<&str>,
        var: Dno,
        src: &mut Src,
        body: &'f [Stmt],
    ) -> Result<Rc_> {
        let (cols, mut rows) = self.next_rows(src, true)?;
        let found = !rows.is_empty();
        if !found {
            self.move_row(var, &cols, None)?;
        }
        while !rows.is_empty() {
            for r in &rows {
                self.move_row(var, &cols, Some(r))?;
                let x = self.exec_stmts(body)?;
                if let Some(x) = self.loop_rc(x, label) {
                    self.set_found(found);
                    return Ok(x);
                }
            }
            rows = self.next_rows(src, false)?.1;
        }
        self.set_found(found);
        Ok(Rc_::Ok)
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
        let arrtype = self.type_info(t)?.base;
        let elem = self.type_info(arrtype)?.element;
        if elem == 0 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "FOREACH expression must yield an array, not type %s",
                self.cx.format_type_be(t)
            ));
        }
        let einfo = self.type_info(elem)?.elem(elem);
        let arr = ext::array::Array::decode(v.as_bytes(), &einfo).map_err(crate::pg)?;
        let ndim = arr.dims.len() as i32;
        if slice < 0 || slice > ndim {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "slice dimension (%d) is out of the valid range 0..%d", slice, ndim
            ));
        }
        let (vt, _, _) = self.datum_type_info(varno)?;
        let var_is_array = matches!(&self.func.datums[varno], nodes::Datum::Var(_))
            && self.type_info(self.type_info(vt)?.base)?.element != 0;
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
            let items = if n == 0 {
                Vec::new()
            } else {
                arr.items
                    .chunks(n)
                    .map(|c| {
                        let a = ext::array::Array {
                            elemtype: arr.elemtype,
                            dims: dims.clone(),
                            lbounds: lbounds.clone(),
                            items: c.to_vec(),
                        };
                        Some(a.encode(&einfo))
                    })
                    .collect()
            };
            (items, arrtype)
        } else {
            (arr.items, elem)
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
                let bt = self.base_type(t);
                if bt != RECORD && self.typ(bt).is_none_or(|ty| ty.typtype != b'c') {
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
    fn check_row_types(&self, cols: &[Column]) -> Result<()> {
        if self.named_rowtype(self.func.fn_rettype).is_none() {
            return Ok(());
        }
        let want = (self.cx.type_columns(self.func.fn_rettype)).map_err(crate::pg)?;
        let want: Vec<_> = want.into_iter().filter(|a| !a.dropped).collect();
        if want.len() != cols.len() {
            return Ok(()); // coerce_row reports the count mismatch
        }
        for (i, (a, c)) in want.iter().zip(cols).enumerate() {
            if a.typid != c.typid {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "returned record type does not match expected record type"
                )
                .detail(
                    "Returned type %s does not match expected type %s in column \"%s\" (position %d).",
                    vec![
                        Arg::from(self.cx.format_type_be(c.typid)),
                        Arg::from(self.cx.format_type_be(a.typid)),
                        Arg::from(a.name.clone()),
                        Arg::from(i as i32 + 1),
                    ],
                ));
            }
        }
        Ok(())
    }

    /// A row of columns `cols` as the function's result row type.
    fn coerce_row(&mut self, cols: &[Column], v: Row) -> Result<Row> {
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
            out.push(self.cast(v[i].clone(), cols[i].typid, cols[i].typmod, *t, *m)?);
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
                let p = self.stmt_plan(q)?;
                if !p.plan.returns_tuples {
                    let e = &self.func.exprs[q];
                    return Err(spi_error(not_tuples(&p.plan), e.mode, &e.query));
                }
                self.exec_plan(q, &p, 0)?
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
            if c.typid != *t && !self.binary_coercible(c.typid, *t) {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "structure of query does not match function result type"
                )
                .detail(
                    "Returned type %s does not match expected type %s in column %d.",
                    vec![
                        Arg::from(self.cx.format_type_be(c.typid)),
                        Arg::from(self.cx.format_type_be(*t)),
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
        self.base_type(a) == self.base_type(b)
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
                self.frame.annotated.set(true);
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
        // (the Cx adds this frame's line)
        self.cx.notice(ext::host::error(e));
        Ok(())
    }

    /// `make_callstmt_target`: the variables a CALL's OUT values go to.
    // matches src/pl/plpgsql/src/pl_exec.c make_callstmt_target
    fn call_targets(&mut self, expr: ExprId) -> Result<Vec<Dno>> {
        let p = self.plan(expr)?;
        let PlanKind::Call { proc, out_args } = &p.plan.kind else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "query for CALL statement is not a CallStmt"
            ));
        };
        let args = self.cx.proc(*proc).map_or_else(|_| Vec::new(), |p| p.args);
        let mut out = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if !matches!(a.mode, ext::lang::ArgMode::Out | ext::lang::ArgMode::InOut) {
                continue;
            }
            match out_args.get(out.len()) {
                Some(Some(id)) => {
                    let dno = id - 1;
                    self.check_assignable(dno)?;
                    out.push(dno);
                }
                _ => {
                    return Err(match &a.name {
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
        // "SELECT expr INTO var": a simple expression evaluated directly,
        // without the executor (and its hooks)
        // (matches src/pl/plpgsql/src/pl_exec.c exec_stmt_execsql)
        if into
            && let Some(t) = target
            && let nodes::Datum::Row(row) = &self.func.datums[t]
            && let [var] = row.varnos[..]
            && self.stmt_plan(id)?.plan.simple
            && !self.func.exprs[id].simple_in_use.get()
        {
            let (v, ty, m) = self.eval_expr(id)?;
            self.assign_value(var, v, ty, m)?;
            self.set_found(true);
            self.eval_processed = 1;
            return Ok(());
        }
        let too_many = self.xcheck(crate::comp::XCHECK_TOOMANYROWS);
        let r = self.run_expr(id, 0)?;
        self.eval_processed = r.processed;
        if r.command != ext::Command::Utility {
            self.set_found(r.processed != 0);
        }
        if into {
            use ext::Command as C;
            let mod_stmt = matches!(r.command, C::Insert | C::Update | C::Delete | C::Merge);
            let level = if strict || mod_stmt {
                Some(Severity::Error)
            } else {
                too_many
            };
            self.assign_into(target, strict, level, true, &r, Some(id))?;
        } else if r.command == ext::Command::Utility && !r.columns.is_empty() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "query has no destination for result data"
            ));
        } else if r.command == ext::Command::Select {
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
        if r.columns.is_empty() && r.command != ext::Command::Select {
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
        cols: &[Column],
        row: Option<&Row>,
    ) -> Result<()> {
        self.move_row(target, cols, row)
    }

    /// EXECUTE's query: the string, run with the USING values
    /// (`SPI_execute_extended`, atomic).
    fn dynamic(
        &mut self,
        query: ExprId,
        params: &[ExprId],
        limit: u64,
        must_return_tuples: bool,
    ) -> Result<Res> {
        let (sql, vals, types) = self.dyn_query(query, params)?;
        let params: Vec<ext::Param> = types.into_iter().zip(vals).collect();
        let mut check = |p: &ext::lang::Plan| -> ext::Result<()> {
            let e = if p.kind == PlanKind::Transaction {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "EXECUTE of transaction commands is not implemented"
                )
            } else if must_return_tuples && !p.returns_tuples {
                spi_error(not_tuples(p), RawParseMode::Default, &sql)
            } else if p.tag == "SELECT INTO" {
                spi_error(
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "EXECUTE of SELECT ... INTO is not implemented"
                    )
                    .hint(
                        "You might want to use EXECUTE ... INTO or EXECUTE CREATE TABLE ... AS instead.",
                        vec![],
                    ),
                    RawParseMode::Default,
                    &sql,
                )
            } else {
                return Ok(());
            };
            Err(ext::host::error(e))
        };
        self.in_stmt(Sql::Text(sql.clone()), |s| {
            (s.cx).execute_oneshot(&sql, &params, s.read_only, limit, &mut check)
        })
        .map(res)
    }

    /// EXECUTE's query string and USING values and their types.
    fn dyn_query(
        &mut self,
        query: ExprId,
        params: &[ExprId],
    ) -> Result<(String, Vec<Option<Datum>>, Vec<Oid>)> {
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
        Ok((sql, vals, types))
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
                    // error_context_stack, innermost first
                    let mut lines = Vec::new();
                    for f in self.st.borrow().ctx_stack.iter().rev() {
                        lines.extend(f.sql_line().as_ref().map(Msg::render));
                        lines.push(f.line().render());
                    }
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
            Val::Scalar { value: Some(v), .. } => Ok(text_out(v)),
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
                let n = text_out(v);
                if self.in_stmt(Sql::None, |s| s.cx.cursor_exists(&n))? {
                    return Err(error!(
                        sqlstate::DUPLICATE_CURSOR,
                        "cursor \"%s\" already in use", n
                    ));
                }
                Some(n)
            }
            _ => None,
        };
        let decl = match &func.datums[curvar] {
            nodes::Datum::Var(v) => v.cursor.clone(),
            _ => None,
        };
        let opts = options | decl.as_ref().map_or(0, |c| c.options);
        let scroll = if opts & parser::ast::CURSOR_OPT_SCROLL != 0 {
            Some(true)
        } else if opts & parser::ast::CURSOR_OPT_NO_SCROLL != 0 {
            Some(false)
        } else {
            None
        };
        let c = self.open_cursor_query(
            name.as_deref(),
            (scroll, opts),
            query,
            dynquery,
            params,
            &decl,
            argquery,
        )?;
        if name.is_none() {
            self.unnamed_bound.push(curvar);
            if let Err(e) = self.check_assignable(curvar) {
                self.unnamed_bound.pop();
                return Err(e);
            }
        }
        if let Val::Scalar { value, .. } = &mut self.vals[curvar] {
            *value = Some(text_datum(&c.name));
        }
        Ok(c.name)
    }

    /// Open OPEN's query as portal `name` (`None`: a new name).
    #[allow(clippy::too_many_arguments)]
    fn open_cursor_query(
        &mut self,
        name: Option<&str>,
        (scroll, opts): (Option<bool>, i32),
        query: Option<ExprId>,
        dynquery: Option<ExprId>,
        params: &[ExprId],
        decl: &Option<nodes::CursorDecl>,
        argquery: Option<ExprId>,
    ) -> Result<Cursor> {
        let q = if let Some(q) = query {
            q
        } else if let Some(d) = dynquery {
            // exec_dynquery_with_params + SPI_cursor_parse_open
            let (sql, vals, types) = self.dyn_query(d, params)?;
            let plan = self.in_stmt(Sql::Text(sql.clone()), |s| {
                s.cx.prepare_cursor(&sql, &types, opts)
            })?;
            return self.in_stmt(Sql::Text(sql), |s| {
                (s.cx).cursor_open(&plan, Params::Values(&vals), s.read_only, name, scroll)
            });
        } else if let Some(c) = decl {
            if let Some(a) = argquery {
                // Assign the arguments to the cursor's argument variables.
                let r = self.run_expr(a, 0)?;
                let row = r.rows.first().cloned();
                if let Some(ar) = c.argrow {
                    self.move_row(ar, &r.columns, row.as_ref())?;
                }
            }
            c.query
        } else {
            unreachable!("OPEN without a query")
        };
        let p = self.plan_opts(q, opts)?;
        self.in_stmt(Sql::Expr(q), |s| {
            let fetch = |i| s.fetch_param(i);
            (s.cx).cursor_open(&p.plan, Params::Fetch(&fetch), s.read_only, name, scroll)
        })
    }

    /// `exec_stmt_fetch` (FETCH and MOVE).
    fn exec_fetch(&mut self, f: &nodes::Fetch) -> Result<()> {
        let c = Cursor {
            name: self.cursor_name(f.curvar)?,
        };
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
            FetchDir::Forward => FetchDirection::Forward,
            FetchDir::Backward => FetchDirection::Backward,
            FetchDir::Absolute => FetchDirection::Absolute,
            FetchDir::Relative => FetchDirection::Relative,
        };
        if f.is_move {
            let n = self.in_stmt(Sql::None, |s| s.cx.cursor_move(&c, dir, how_many))?;
            self.eval_processed = n;
            self.set_found(n != 0);
        } else {
            let r = self.in_stmt(Sql::None, |s| s.cx.cursor_fetch(&c, dir, how_many))?;
            let target = f.target.expect("FETCH target");
            self.move_row(target, &r.columns, r.rows.first())?;
            self.eval_processed = r.rows.len() as u64;
            self.set_found(!r.rows.is_empty());
        }
        Ok(())
    }
}

/// Where a FOR loop's rows come from.
enum Src<'c> {
    /// A cursor, fetching ahead or not.
    Cursor(&'c Cursor, bool),
    /// Rows already there.
    Rows(Option<Res>),
}

/// A utility statement that returns rows (`PORTAL_UTIL_SELECT`).
fn is_util_select(p: &ext::lang::Plan) -> bool {
    p.kind == PlanKind::Utility && p.returns_tuples
}

/// SPI's must_return_tuples error (a SELECT returning nothing must be
/// SELECT INTO).
fn not_tuples(p: &ext::lang::Plan) -> PgError {
    let tag = match p.tag.as_str() {
        "SELECT" => "SELECT INTO",
        t => t,
    };
    error!(
        sqlstate::SYNTAX_ERROR,
        "%s query does not return tuples", tag
    )
}

fn composite_not_supported() -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "composite values in PL/pgSQL expressions are not supported yet"
    )
}

/// Names in a function's queries (`plpgsql_parser_setup`): its datums as
/// parameter `dno + 1`, of the types they had when it was prepared.
/// (`Weak`: the function keeps its plans, which keep this.)
struct Names {
    func: Weak<Function>,
    ns: Option<usize>,
    /// Per datum, `plpgsql_exec_get_datum_type_info` at prepare.
    types: Vec<Result<(Oid, i32, Oid)>>,
    enrs: Vec<EnrCols>,
}

impl Names {
    /// `make_datum_param`.
    fn param(&self, dno: Dno) -> ext::Result<Option<ext::lang::ParamRef>> {
        match &self.types[dno] {
            Ok((typid, typmod, collation)) => Ok(Some(ext::lang::ParamRef {
                id: dno + 1,
                typid: *typid,
                typmod: *typmod,
                collation: *collation,
            })),
            Err(e) => {
                // (no errposition in stock)
                let mut e = ext::host::error(e.clone());
                e.position = Some(0);
                Err(e)
            }
        }
    }

    /// `resolve_column_ref`.
    fn resolve(
        &self,
        names: &[Option<&str>],
        error_if_no_field: bool,
    ) -> ext::Result<Option<ext::lang::ParamRef>> {
        let Some(func) = self.func.upgrade() else {
            return Ok(None);
        };
        let (name1, name2, name3, colname, nscalar, nwhole, nfield) = match names {
            [Some(a)] => (*a, None, None, None, 1, 1, 0),
            [Some(a), None] => (*a, Some("*"), None, None, 0, 1, 0),
            [Some(a), Some(b)] => (*a, Some(*b), None, Some(*b), 2, 2, 1),
            [Some(a), Some(b), None] => (*a, Some(*b), Some("*"), None, 0, 2, 0),
            [Some(a), Some(b), Some(c)] => (*a, Some(*b), Some(*c), Some(*c), 0, 0, 2),
            _ => return Ok(None),
        };
        let Some((it, nnames)) = ns_lookup(&func.ns, self.ns, false, name1, name2, name3) else {
            return Ok(None);
        };
        match it.kind {
            NsKind::Var if nnames == nscalar => self.param(it.itemno),
            NsKind::Rec => {
                if nnames == nwhole {
                    return self.param(it.itemno);
                }
                if nnames == nfield {
                    let colname = colname.unwrap_or("");
                    if let Some(i) = func.datums.iter().position(|d| {
                        matches!(d, nodes::Datum::RecField(r) if r.recparentno == it.itemno && r.fieldname == colname)
                    }) {
                        return self.param(i);
                    }
                    if error_if_no_field {
                        return Err(ext::host::error(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "field name \"%s\" is a reserved key word", colname
                            )
                            .hint("Use double quotes to quote it.", vec![]),
                        ));
                    }
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn resolve_option(&self) -> Resolve {
        self.func
            .upgrade()
            .map_or(Resolve::Error, |f| f.resolve_option)
    }
}

impl ext::lang::Resolver for Names {
    fn pre_column_ref(&self, names: &[Option<&str>]) -> ext::Result<Option<ext::lang::ParamRef>> {
        if self.resolve_option() == Resolve::Variable {
            return self.resolve(names, false);
        }
        Ok(None)
    }

    fn post_column_ref(
        &self,
        names: &[Option<&str>],
        found: bool,
    ) -> ext::Result<Option<ext::lang::ParamRef>> {
        let r = self.resolve_option();
        if r == Resolve::Variable || (r == Resolve::Column && found) {
            return Ok(None);
        }
        let mine = self.resolve(names, !found)?;
        if mine.is_some() && found {
            let name: Vec<&str> = names.iter().map(|n| n.unwrap_or("*")).collect();
            return Err(ext::host::error(
                error!(
                    sqlstate::AMBIGUOUS_COLUMN,
                    "column reference \"%s\" is ambiguous",
                    name.join(".")
                )
                .detail(
                    "It could refer to either a PL/pgSQL variable or a table column.",
                    vec![],
                ),
            ));
        }
        Ok(mine)
    }

    fn param_ref(&self, n: i32) -> ext::Result<Option<ext::lang::ParamRef>> {
        let Some(func) = self.func.upgrade() else {
            return Ok(None);
        };
        let name = format!("${n}");
        match ns_lookup(&func.ns, self.ns, false, &name, None, None) {
            Some((it, _)) => self.param(it.itemno),
            None => Ok(None),
        }
    }

    fn transition_table(&self, name: &str) -> Option<Vec<ext::Column>> {
        let e = self.enrs.iter().find(|e| e.0 == name)?;
        Some(
            (e.1.iter())
                .map(|(name, typid, typmod)| ext::Column {
                    name: name.clone(),
                    typid: *typid,
                    typmod: *typmod,
                })
                .collect(),
        )
    }
}

#[allow(dead_code)]
fn unused() -> (Oid, bool) {
    (REFCURSOR, valid_sqlstate(""))
}
