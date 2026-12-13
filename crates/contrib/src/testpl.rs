//! `testpl`: a tiny procedural language on the extension API's language
//! API ([`ext::lang`]), for tests only (the `testpl` feature; the server's
//! tests turn it on). It stands in for PL/Python and PL/Perl, which are
//! not shipped: the server-side cases of their regression tests run on it
//! (crates/server/tests/sql/testpl*.sql).
//!
//! A body is lines of `command rest`; the function returns what the last
//! command gave. Commands:
//! - `query SQL`: run SQL with the input arguments as `$1`, ...; the
//!   result is the rows (SETOF), the first row (a row type or OUT
//!   parameters) or the first value.
//! - `plan SQL`: like `query`, through a plan kept per function and line
//!   for the session.
//! - `notice TEXT`, `elog LEVEL TEXT` (info, notice, warning, error),
//!   `error TEXT`.
//! - a routine of [`ROUTINES`] by name (the ported PL/Python and PL/Perl
//!   function bodies), taking the rest of the line as its text.
//!
//! The validator and DO check each command and the declarations (`type`,
//! `coltype`, `rowtype`) first, errors pointing into the statement.
//!
//! Errors get a `testpl function "name"` CONTEXT line (DO blocks: `testpl
//! anonymous code block`). Values are text in the language, except types
//! with a transform: `bool` with [`from_bool`] is a [`Val::Bool`].

use ext::lang::{
    EventTriggerData, FetchDirection, Language, ParamRef, Params, ParseMode, Plan, Proc, Resolver,
    Return, SubXact, session_state,
};
use ext::typoid::TEXT;
use ext::{
    Cx, Datum, Error, Function, Library, Oid, QueryResult, Registry, Result, SqlState, TriggerData,
    args, error, report, sqlstate,
};
use std::any::Any;
use std::collections::HashMap;

pub const LIBRARY: Library = Library {
    name: "testpl",
    register: |r: &mut Registry| {
        for s in [
            "testpl_call_handler",
            "testpl_inline_handler",
            "testpl_validator",
        ] {
            r.add(s, Function::Language(&TESTPL));
        }
        r.add("testpl_from_bool", Function::FromSql(from_bool));
        r.add("testpl_to_bool", Function::ToSql(to_bool));
        r.xact_hook(&TESTPL);
    },
};

struct TestPl;
static TESTPL: TestPl = TestPl;

/// The transaction events seen (the last 32), in session state
/// `testpl.xact` (a `RefCell<Vec<String>>`): the server's tests check
/// the callbacks with it.
impl ext::hooks::XactHook for TestPl {
    fn xact(&self, cx: &dyn Cx, event: ext::hooks::XactEvent) -> Result<()> {
        record(cx, format!("{event:?}"))
    }
    fn subxact(&self, cx: &dyn Cx, event: ext::hooks::SubXactEvent, level: u32) -> Result<()> {
        record(cx, format!("{event:?} {level}"))
    }
}

fn record(cx: &dyn Cx, event: String) -> Result<()> {
    let st = cx.session_state("testpl.xact", &mut || {
        std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()))
    })?;
    if let Some(log) = st.downcast_ref::<std::cell::RefCell<Vec<String>>>() {
        let mut log = log.borrow_mut();
        if log.len() == 32 {
            log.remove(0);
        }
        log.push(event);
    }
    Ok(())
}

/// A value in the language.
#[derive(Debug, PartialEq)]
pub enum Val {
    Text(String),
    Bool(bool),
}

fn from_bool(_: &dyn Cx, d: &Datum) -> Result<Box<dyn Any>> {
    Ok(Box::new(Val::Bool(d.as_bool())))
}

fn to_bool(cx: &dyn Cx, v: &dyn Any) -> Result<Datum> {
    match v.downcast_ref::<Val>() {
        Some(Val::Bool(b)) => {
            cx.notice(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "%s",
                format!("testpl_to_bool({b})")
            ));
            Ok(Datum::from_bool(*b))
        }
        _ => Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "testpl value is not a boolean"
        )),
    }
}

/// The session's state (plpython's `GD` and `SD`, kept plans).
#[derive(Default)]
struct State {
    gd: HashMap<String, String>,
    /// Calls per function (`SD`).
    calls: HashMap<Oid, i32>,
    /// Kept plans per function and line.
    plans: HashMap<(Oid, usize), Plan>,
    /// Kept plans of `resolve` per function and text.
    resolved: HashMap<(Oid, String), Plan>,
    prepares: i32,
}

/// One run of a body.
struct Run<'a> {
    cx: &'a dyn Cx,
    /// `None` in a DO block.
    f: Option<&'a Proc>,
    args: &'a [Option<Datum>],
    trigger: Option<&'a TriggerData<'a>>,
    event: Option<&'a EventTriggerData<'a>>,
}

type Routine = fn(&Run, &str) -> Result<Out>;

/// What a command gives.
enum Out {
    Rows(QueryResult),
    Return(Return),
    Trigger(Option<Vec<Option<Datum>>>),
    Nothing,
}

/// The ported function bodies.
const ROUTINES: &[(&str, Routine)] = &[
    ("fields", fields),
    ("make_row", make_row),
    ("trig_show", trig_show),
    ("show", |r, sql| show(r, r.query(sql)?)),
    ("show_plan", |r, sql| show(r, r.plan(usize::MAX, sql)?)),
    ("trig_modify", trig_modify),
    ("trig_skip", |_, _| Ok(Out::Trigger(None))),
    ("snitch", snitch),
    ("prepares", |r, _| {
        let st = session_state::<State>(r.cx, "testpl")?;
        let n = st.borrow().prepares;
        r.value_int(n)
    }),
    ("cursor_sum", cursor_sum),
    ("cursor_open", cursor_open),
    ("result_meta", result_meta),
    ("resolve", |r, sql| r.resolve(sql, ParseMode::Default)),
    ("resolve_expr", |r, sql| r.resolve(sql, ParseMode::Expr)),
    ("resolve_fetch", |r, sql| r.resolve_fetch(sql)),
    ("simple", |r, e| r.simple(e)),
    ("simple_loop", simple_loop),
    ("record", remake_record),
    ("kept_record", kept_record),
    ("subxact_ddl", subxact_ddl),
    ("cast", cast),
    ("execute", execute),
    ("cursor_named", cursor_named),
    ("cursor_fetch", cursor_fetch),
    ("cursor_move", cursor_move),
    ("cursor_exists", |r, name| {
        let e = r.cx.cursor_exists(name)?;
        r.notice(format!("cursor {name} exists: {e}"));
        Ok(Out::Nothing)
    }),
    ("cursor_close", |r, name| {
        r.cx.cursor_close(ext::lang::Cursor { name: name.into() })?;
        Ok(Out::Nothing)
    }),
    ("describe", describe),
    ("subxact_ctx", subxact_ctx),
    ("subxact_nested", subxact_nested),
    ("subxact_unclosed", subxact_unclosed),
    ("subxact_wrong_order", subxact_wrong_order),
    ("catch", catch),
    ("raise_full", raise_full),
    ("gd_set", gd_set),
    ("gd_get", gd_get),
    ("sd_calls", sd_calls),
    ("show_args", show_args),
    ("ret_bool", ret_bool),
    ("commit", |r, rest| end_xact(r, true, rest)),
    ("rollback", |r, rest| end_xact(r, false, rest)),
    ("cursor_loop", cursor_loop),
    ("subxact_commit", subxact_commit),
    ("type", |r, name| {
        let (t, typmod) = r.cx.parse_type(name)?;
        type_notice(r, name, t, typmod)
    }),
    ("coltype", |r, name| {
        let (rel, col) = name.rsplit_once('.').unwrap_or(("", name));
        let rel: Vec<&str> = rel.split('.').collect();
        let (t, typmod, coll) = r.cx.column_type(&rel, col)?;
        r.notice(format!("{name}%TYPE: collation {coll}"));
        type_notice(r, name, t, typmod)
    }),
    ("rowtype", |r, name| {
        let rel: Vec<&str> = name.split('.').collect();
        let t = r.cx.relation_rowtype(&rel)?;
        type_notice(r, name, t, -1)
    }),
    ("signature", |r, _| {
        let oid = r.f.map_or(0, |f| f.oid);
        r.notice(r.cx.format_procedure(oid));
        Ok(Out::Nothing)
    }),
];

fn routine(name: &str) -> Option<Routine> {
    ROUTINES.iter().find(|r| r.0 == name).map(|r| r.1)
}

fn split(line: &str) -> (&str, &str) {
    let line = line.trim();
    match line.split_once(char::is_whitespace) {
        Some((c, rest)) => (c, rest.trim()),
        None => (line, ""),
    }
}

fn lines(src: &str) -> impl Iterator<Item = (usize, &str)> {
    src.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with("--"))
}

fn known(cmd: &str) -> bool {
    matches!(cmd, "query" | "plan" | "notice" | "elog" | "error") || routine(cmd).is_some()
}

/// Check a body as a compiler would (validator, DO): each command exists,
/// declarations (`type`, `coltype`, `rowtype`) name what exists; errors
/// point into the body (`plpgsql_scanner_errposition`) and then into the
/// statement ([`Cx::parse_error_transpose`]).
fn compile(cx: &dyn Cx, src: &str) -> Result<()> {
    let mut at = 0;
    for line in src.split_inclusive('\n') {
        let start = at;
        at += line.chars().count();
        let t = line.trim();
        if t.is_empty() || t.starts_with("--") {
            continue;
        }
        // 1-based character positions of the command and its argument
        let (cmd, rest) = split(line);
        let ws = |s: &str| s.chars().take_while(|c| c.is_whitespace()).count();
        let cmd_pos = start + ws(line) + 1;
        let rest_pos = cmd_pos + cmd.chars().count() + ws(&line.trim_start()[cmd.len()..]);
        let at_pos = |mut e: Error, base: usize| {
            let p = e.position.take().filter(|&p| p > 0).unwrap_or(1);
            e.internal_position = Some((base as u32) + p - 1);
            e.internal_query = Some(src.to_string());
            e
        };
        if !known(cmd) {
            return Err(at_pos(no_command(cmd), cmd_pos));
        }
        let r = match cmd {
            "type" => cx.parse_type(rest).map(drop),
            "coltype" => {
                let (rel, col) = rest.rsplit_once('.').unwrap_or(("", rest));
                let rel: Vec<&str> = rel.split('.').collect();
                cx.column_type(&rel, col).map(drop)
            }
            "rowtype" => {
                let rel: Vec<&str> = rest.split('.').collect();
                cx.relation_rowtype(&rel).map(drop)
            }
            _ => Ok(()),
        };
        r.map_err(|e| at_pos(e, rest_pos))?;
    }
    Ok(())
}

fn no_command(cmd: &str) -> Error {
    error!(
        sqlstate::SYNTAX_ERROR,
        "testpl command \"%s\" does not exist", cmd
    )
}

impl Run<'_> {
    /// Run `src` with the call's line on the error context stack
    /// (`plpgsql_exec_error_callback`): the notices and errors of its
    /// queries get it, as do its own errors.
    fn framed(&self, src: &str) -> Result<Out> {
        let name = self.f.map(|f| f.name.clone());
        let c =
            (self.cx).push_error_context(std::rc::Rc::new(move |e| context(name.as_deref(), e)));
        let r = self.body(src);
        self.cx.pop_error_context(c);
        r.map_err(|e| context(self.f.map(|f| f.name.as_str()), e))
    }

    fn read_only(&self) -> bool {
        self.f.is_some_and(Proc::read_only)
    }

    /// The input arguments as query parameters.
    fn params(&self) -> Vec<(Oid, Option<Datum>)> {
        let types: Vec<Oid> = self
            .f
            .map_or(vec![], |f| f.inputs().map(|a| a.typid).collect());
        (self.args.iter().enumerate())
            .map(|(i, v)| {
                let t = match self.cx.arg_type(i) {
                    0 => types.get(i).copied().unwrap_or(TEXT),
                    t => t,
                };
                (t, v.clone())
            })
            .collect()
    }

    fn query(&self, sql: &str) -> Result<QueryResult> {
        self.cx.query(sql, &self.params(), self.read_only(), 0)
    }

    /// Argument `i` as the language sees it.
    fn arg(&self, i: usize) -> Result<Option<Val>> {
        let Some(d) = self.args.get(i).cloned().flatten() else {
            return Ok(None);
        };
        let typ = self.params()[i].0;
        if let Some(from) = self.cx.transform(typ)?.and_then(|t| t.from_sql) {
            let v = from(self.cx, &d)?;
            return match v.downcast::<Val>() {
                Ok(v) => Ok(Some(*v)),
                Err(_) => Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "transform did not return a testpl value"
                )),
            };
        }
        Ok(Some(Val::Text(self.cx.type_output(typ, &d)?)))
    }

    fn arg_text(&self, i: usize) -> Result<Option<String>> {
        Ok(self.arg(i)?.map(|v| match v {
            Val::Text(s) => s,
            Val::Bool(b) => b.to_string(),
        }))
    }

    fn text(&self, s: &str) -> Result<Datum> {
        self.cx.type_input(TEXT, s, -1)
    }

    fn value_text(&self, s: &str) -> Result<Out> {
        Ok(Out::Return(Return::Value(Some(self.text(s)?))))
    }

    fn value_int(&self, n: i32) -> Result<Out> {
        Ok(Out::Return(Return::Value(Some(Datum::from_i32(n)))))
    }

    fn notice(&self, msg: String) {
        self.cx
            .notice(report!(Notice, sqlstate::SUCCESSFUL_COMPLETION, "%s", msg));
    }

    /// Run the body; the last command's output.
    fn body(&self, src: &str) -> Result<Out> {
        let mut out = Out::Nothing;
        for (n, line) in lines(src) {
            out = self.command(n, line)?;
        }
        Ok(out)
    }

    fn command(&self, n: usize, line: &str) -> Result<Out> {
        let (cmd, rest) = split(line);
        Ok(match cmd {
            "query" => Out::Rows(self.query(rest)?),
            "plan" => Out::Rows(self.plan(n, rest)?),
            "notice" => {
                self.notice(rest.to_string());
                Out::Nothing
            }
            "error" => return Err(error!(sqlstate::RAISE_EXCEPTION, "%s", rest)),
            "elog" => {
                let (level, msg) = split(rest);
                let e = match level {
                    "info" => report!(Info, sqlstate::SUCCESSFUL_COMPLETION, "%s", msg),
                    "notice" => report!(Notice, sqlstate::SUCCESSFUL_COMPLETION, "%s", msg),
                    "warning" => report!(Warning, sqlstate::WARNING, "%s", msg),
                    _ => return Err(error!(sqlstate::RAISE_EXCEPTION, "%s", msg)),
                };
                self.cx.notice(e);
                Out::Nothing
            }
            _ => match routine(cmd) {
                Some(r) => r(self, rest)?,
                None => return Err(no_command(cmd)),
            },
        })
    }

    /// `plan SQL` (plpython's `SD["plan"] = plpy.prepare(...)`).
    fn plan(&self, n: usize, sql: &str) -> Result<QueryResult> {
        let st = session_state::<State>(self.cx, "testpl")?;
        let key = (self.f.map_or(0, |f| f.oid), n);
        let cached = st.borrow().plans.get(&key).cloned();
        let plan = match cached {
            Some(p) => p,
            None => {
                let types: Vec<Oid> = self.params().iter().map(|p| p.0).collect();
                let p = self.cx.prepare(sql, &types)?;
                let mut st = st.borrow_mut();
                st.prepares += 1;
                st.plans.insert(key, p.clone());
                p
            }
        };
        self.cx
            .execute_plan(&plan, Params::Values(self.args), self.read_only(), 0)
    }

    /// A query's rows as the function's result.
    fn result(&self, r: QueryResult) -> Result<Return> {
        let Some(f) = self.f else {
            return Ok(Return::Value(None));
        };
        let rowtype = f.outputs().next().is_some()
            || (f.rettype != ext::typoid::RECORD && self.cx.is_rowtype(f.rettype));
        if f.retset {
            let rows: Vec<_> = (r.rows.into_iter())
                .map(|mut row| {
                    if !rowtype && f.rettype != ext::typoid::RECORD {
                        row.truncate(1);
                    }
                    Ok(row)
                })
                .collect();
            return Ok(Return::Set(Box::new(rows.into_iter())));
        }
        let first = r.rows.into_iter().next();
        if rowtype {
            return Ok(match first {
                Some(row) => Return::Row(row),
                None => Return::Value(None),
            });
        }
        Ok(Return::Value(
            first.and_then(|r| r.into_iter().next().flatten()),
        ))
    }
}

/// The call's CONTEXT line added to `e` (`testpl anonymous code block`
/// for a DO block), unless it is there: an error from a Cx call got it
/// from the error context callback ([`Run::framed`]).
fn context(name: Option<&str>, mut e: Error) -> Error {
    let line = match name {
        Some(n) => ext::Msg {
            id: "testpl function \"%s\"",
            args: args![n],
        },
        None => ext::Msg {
            id: "testpl anonymous code block",
            args: vec![],
        },
    };
    if e.context.last() != Some(&line) {
        e.context.push(line);
    }
    e
}

impl Language for TestPl {
    fn call(&self, cx: &dyn Cx, f: &Proc, args: &[Option<Datum>]) -> Result<Return> {
        let run = Run {
            cx,
            f: Some(f),
            args,
            trigger: None,
            event: None,
        };
        let out = run.framed(&f.source)?;
        match out {
            Out::Rows(r) => run.result(r),
            Out::Return(r) => Ok(r),
            Out::Trigger(_) | Out::Nothing => Ok(Return::Value(None)),
        }
    }

    fn trigger(
        &self,
        cx: &dyn Cx,
        f: &Proc,
        t: &TriggerData,
    ) -> Result<Option<Vec<Option<Datum>>>> {
        let run = Run {
            cx,
            f: Some(f),
            args: &[],
            trigger: Some(t),
            event: None,
        };
        match run.framed(&f.source)? {
            Out::Trigger(row) => Ok(row),
            // like plpython's `return None`: the row as it is
            _ if t.for_row() && !t.after() => Ok(t.new.clone().or_else(|| t.old.clone())),
            _ => Ok(None),
        }
    }

    fn event_trigger(&self, cx: &dyn Cx, f: &Proc, e: &EventTriggerData) -> Result<()> {
        let run = Run {
            cx,
            f: Some(f),
            args: &[],
            trigger: None,
            event: Some(e),
        };
        run.framed(&f.source).map(drop)
    }

    fn inline(&self, cx: &dyn Cx, source: &str) -> Result<()> {
        compile(cx, source).map_err(|e| cx.parse_error_transpose(e, source))?;
        let run = Run {
            cx,
            f: None,
            args: &[],
            trigger: None,
            event: None,
        };
        run.framed(source).map(drop)
    }

    fn validate(&self, cx: &dyn Cx, f: &Proc) -> Result<()> {
        if cx.guc("check_function_bodies")?.as_deref() == Some("off") {
            return Ok(());
        }
        compile(cx, &f.source).map_err(|e| cx.parse_error_transpose(e, &f.source))
    }
}

// --- the routines ---

/// A row as `name=value` pairs.
fn row_text(cx: &dyn Cx, cols: &[ext::Column], row: &[Option<Datum>]) -> Result<String> {
    let mut parts = Vec::new();
    for (c, v) in cols.iter().zip(row) {
        if c.typid == 0 {
            continue;
        }
        let v = match v {
            Some(d) => cx.type_output(c.typid, d)?,
            None => "NULL".into(),
        };
        parts.push(format!("{}={}", c.name, v));
    }
    Ok(parts.join(" "))
}

/// `show SQL` / `show_plan SQL`: a query's rows as notices, `name=value`
/// pairs per row (a trigger reading its transition tables).
fn show(r: &Run, q: QueryResult) -> Result<Out> {
    for row in &q.rows {
        r.notice(row_text(r.cx, &q.columns, row)?);
    }
    Ok(Out::Nothing)
}

/// plpython_composite: a composite argument taken apart.
fn fields(r: &Run, _: &str) -> Result<Out> {
    let Some(d) = r.args.first().cloned().flatten() else {
        return Ok(Out::Return(Return::Value(None)));
    };
    let rec = r.cx.deform(&d)?;
    r.value_text(&row_text(r.cx, &rec.columns, &rec.values)?)
}

/// `record SQL`: the query's first value, a composite: its fields as a
/// notice, and the value made again from them as text (deform,
/// null_record, form).
fn remake_record(r: &Run, sql: &str) -> Result<Out> {
    let q = r.query(sql)?;
    let first = q
        .rows
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next());
    let Some(d) = first.flatten() else {
        return Ok(Out::Return(Return::Value(None)));
    };
    let rec = r.cx.deform(&d)?;
    r.notice(row_text(r.cx, &rec.columns, &rec.values)?);
    let mut again = r.cx.null_record(rec.typid)?;
    again.values = rec.values;
    let d = r.cx.form(&again)?;
    r.value_text(&r.cx.type_output(again.typid, &d)?)
}

/// `kept_record TYPE`: an anonymous record formed from columns, then a
/// record of named type `TYPE` kept across `ALTER TYPE ... ADD ATTRIBUTE`
/// (an expanded record's own descriptor): compared with the type's new
/// one, and datums of either version taken apart with each.
fn kept_record(r: &Run, typ: &str) -> Result<Out> {
    use ext::typoid::{INT4, RECORD};
    let col = |name: &str, typid| ext::Column {
        name: name.into(),
        typid,
        typmod: -1,
    };
    let mut anon =
        r.cx.anonymous_record(vec![col("a", INT4), col("b", TEXT)])?;
    anon.values = vec![Some(Datum::from_i32(1)), Some(r.text("x")?)];
    let d = r.cx.form(&anon)?;
    r.notice(format!("anonymous: {}", r.cx.type_output(RECORD, &d)?));
    let (t, _) = r.cx.parse_type(typ)?;
    let old = r.cx.null_record(t)?;
    let sql = format!("ALTER TYPE {typ} ADD ATTRIBUTE kept_new int");
    r.cx.query(&sql, &[], false, 0)?;
    let new = r.cx.null_record(t)?;
    r.notice(format!(
        "columns old {} new {}; compatible old/old {} old/new {}",
        old.columns.len(),
        new.columns.len(),
        r.cx.records_compatible(&old, &old),
        r.cx.records_compatible(&old, &new),
    ));
    let (d_old, d_new) = (r.cx.form(&old)?, r.cx.form(&new)?);
    for (dn, d) in [("old", &d_old), ("new", &d_new)] {
        for (ln, like) in [("old", &old), ("new", &new)] {
            let got = r.cx.deform_like(d, like);
            r.notice(format!(
                "{dn} datum with {ln} descriptor: {}",
                got.map_or_else(|e| e.message.render(), |v| format!("{} values", v.len()))
            ));
        }
    }
    Ok(Out::Nothing)
}

/// `subxact_ddl`: a type made in a subtransaction is seen, then gone
/// once it rolls back.
fn subxact_ddl(r: &Run, _: &str) -> Result<Out> {
    let s = r.cx.begin_subxact()?;
    r.cx.query("CREATE TYPE ddl_gone AS (x int)", &[], false, 0)?;
    let (t, _) = r.cx.parse_type("ddl_gone")?;
    r.notice(format!("made {}", r.cx.type_info(t)?.name));
    r.cx.rollback_subxact(s)?;
    let after = r.cx.parse_type("ddl_gone");
    r.notice(format!(
        "after rollback: {}",
        after.map_or_else(|e| e.message.render(), |_| "still there".into())
    ));
    Ok(Out::Nothing)
}

/// plpython_composite: a composite result built in the language from the
/// arguments, in order.
fn make_row(r: &Run, _: &str) -> Result<Out> {
    let mut rec = r.cx.null_record(r.cx.result_type())?;
    for (i, v) in r.args.iter().enumerate() {
        if let Some(slot) = rec.values.get_mut(i) {
            *slot = v.clone();
        }
    }
    Ok(Out::Return(Return::Value(Some(r.cx.form(&rec)?))))
}

fn trigger<'a>(r: &'a Run) -> Result<&'a TriggerData<'a>> {
    r.trigger.ok_or_else(|| {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "testpl trigger routine called outside a trigger"
        )
    })
}

/// plpython_trigger's `trigger_data()`: what the trigger fired for.
fn trig_show(r: &Run, _: &str) -> Result<Out> {
    let t = trigger(r)?;
    let when = if t.before() {
        "BEFORE"
    } else if t.instead() {
        "INSTEAD OF"
    } else {
        "AFTER"
    };
    let event = if t.insert() {
        "INSERT"
    } else if t.update() {
        "UPDATE"
    } else if t.delete() {
        "DELETE"
    } else {
        "TRUNCATE"
    };
    r.notice(format!("TD[name] => {}", t.name));
    r.notice(format!("TD[when] => {when}"));
    r.notice(format!(
        "TD[level] => {}",
        if t.for_row() { "ROW" } else { "STATEMENT" }
    ));
    r.notice(format!("TD[event] => {event}"));
    r.notice(format!("TD[table] => {}.{}", t.schema, t.relname));
    r.notice(format!("TD[args] => {}", t.args.join(", ")));
    if t.relid == 0 {
        r.notice("TD[relid] is 0".into());
    }
    if let Some(old) = &t.old {
        r.notice(format!("TD[old] => {}", row_text(r.cx, t.columns, old)?));
    }
    if let Some(new) = &t.new {
        r.notice(format!("TD[new] => {}", row_text(r.cx, t.columns, new)?));
    }
    Ok(Out::Nothing)
}

/// plpython_trigger: `TD["new"][col] = value; return "MODIFY"`.
fn trig_modify(r: &Run, rest: &str) -> Result<Out> {
    let t = trigger(r)?;
    let (col, value) = split(rest);
    let Some(mut new) = t.new.clone() else {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "testpl trigger has no new row"
        ));
    };
    let i = t.fnumber(col).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_COLUMN,
            "column \"%s\" does not exist", col
        )
    })?;
    let c = &t.columns[i];
    new[i] = Some(r.cx.type_input(c.typid, value, c.typmod)?);
    Ok(Out::Trigger(Some(new)))
}

/// plperl_trigger's `perlsnitch`.
fn snitch(r: &Run, _: &str) -> Result<Out> {
    let e = r.event.ok_or_else(|| {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "testpl event trigger routine called outside an event trigger"
        )
    })?;
    r.notice(format!("testpl snitch: {} {}", e.event, e.tag));
    Ok(Out::Nothing)
}

/// plpython_spi's `cursor_fetch`: sum the first column in batches of 2.
fn cursor_sum(r: &Run, sql: &str) -> Result<Out> {
    let cx = r.cx;
    let plan = cx.prepare(sql, &[])?;
    let c = cx.cursor_open(&plan, Params::Values(&[]), r.read_only(), None, None)?;
    let (mut sum, mut batches) = (0i64, 0);
    loop {
        let rows = cx.cursor_fetch(&c, FetchDirection::Forward, 2)?;
        if rows.rows.is_empty() {
            break;
        }
        batches += 1;
        for i in 0..rows.rows.len() {
            if let Some(v) = rows.text(cx, i, 0)? {
                sum += v.parse::<i64>().unwrap_or(0);
            }
        }
    }
    cx.cursor_close(c)?;
    r.value_text(&format!("sum={sum} batches={batches}"))
}

/// A cursor left open for the caller (plpgsql's unbound refcursor).
fn cursor_open(r: &Run, sql: &str) -> Result<Out> {
    let types: Vec<Oid> = r.params().iter().map(|p| p.0).collect();
    let plan = r.cx.prepare(sql, &types)?;
    let c =
        r.cx.cursor_open(&plan, Params::Values(r.args), r.read_only(), None, None)?;
    r.value_text(&c.name)
}

/// plpython_spi's `result_metadata_test` / `result_nrows_test`.
fn result_meta(r: &Run, sql: &str) -> Result<Out> {
    let q = r.query(sql)?;
    let cols: Vec<String> = (q.columns.iter())
        .map(|c| format!("{} {}", c.name, r.cx.format_type(c.typid, c.typmod)))
        .collect();
    r.notice(format!("command: {:?}", q.command));
    r.notice(format!("columns: {}", cols.join(", ")));
    r.notice(format!("processed: {}", q.processed));
    r.value_int(q.processed as i32)
}

/// The function's arguments as variables of [`Cx::prepare_with`]: `$n`
/// is argument n; `arg.name` is argument `name` before table columns; a
/// bare `name` is argument `name` when no column has that name (an error
/// when one does, as PL/pgSQL's `variable_conflict = error`); `tt` is a
/// transition table `(a int4, b varchar(10))`.
struct Args(Vec<(Option<String>, Oid)>);

impl Args {
    fn by_name(&self, name: &str) -> Option<ParamRef> {
        let i = (self.0.iter()).position(|a| a.0.as_deref() == Some(name))?;
        self.param(i + 1)
    }

    fn param(&self, id: usize) -> Option<ParamRef> {
        let typid = self.0.get(id.checked_sub(1)?)?.1;
        Some(ParamRef {
            id,
            typid,
            typmod: -1,
            collation: 0,
        })
    }
}

impl Resolver for Args {
    fn pre_column_ref(&self, names: &[Option<&str>]) -> Result<Option<ParamRef>> {
        Ok(match names {
            [Some("arg"), Some(n)] => self.by_name(n),
            _ => None,
        })
    }

    fn post_column_ref(&self, names: &[Option<&str>], found: bool) -> Result<Option<ParamRef>> {
        let [Some(n)] = names else { return Ok(None) };
        match self.by_name(n) {
            Some(_) if found => Err(error!(
                sqlstate::AMBIGUOUS_COLUMN,
                "column reference \"%s\" is ambiguous", *n
            )),
            p => Ok(p),
        }
    }

    fn param_ref(&self, n: i32) -> Result<Option<ParamRef>> {
        Ok(usize::try_from(n).ok().and_then(|n| self.param(n)))
    }

    fn transition_table(&self, name: &str) -> Option<Vec<ext::Column>> {
        let col = |name: &str, typid, typmod| ext::Column {
            name: name.into(),
            typid,
            typmod,
        };
        (name == "tt").then(|| {
            vec![
                col("a", ext::typoid::INT4, -1),
                col("b", ext::typoid::VARCHAR, 14),
            ]
        })
    }
}

impl Run<'_> {
    fn prepare_with(&self, sql: &str, mode: ParseMode) -> Result<Plan> {
        let names = self
            .f
            .map_or(vec![], |f| f.inputs().map(|a| a.name.clone()).collect());
        let types = self.params().into_iter().map(|p| p.0);
        let args = Args(names.into_iter().zip(types).collect());
        self.cx.prepare_with(sql, mode, std::rc::Rc::new(args), 0)
    }

    /// `resolve SQL`, `resolve_expr EXPR`: run it with the arguments as
    /// variables ([`Args`]), through a plan kept per function and text.
    fn resolve(&self, sql: &str, mode: ParseMode) -> Result<Out> {
        let plan = self.resolved(sql, mode)?;
        let mut params = self.args.to_vec();
        params.resize(params.len().max(plan.types.len()), None);
        let r = self
            .cx
            .execute_plan(&plan, Params::Values(&params), self.read_only(), 0)?;
        Ok(Out::Rows(r))
    }

    /// The plan of `sql` kept per function and text.
    fn resolved(&self, sql: &str, mode: ParseMode) -> Result<Plan> {
        let st = session_state::<State>(self.cx, "testpl")?;
        let key = (self.f.map_or(0, |f| f.oid), sql.to_string());
        let cached = st.borrow().resolved.get(&key).cloned();
        Ok(match cached {
            Some(p) => p,
            None => {
                let p = self.prepare_with(sql, mode)?;
                st.borrow_mut().resolved.insert(key, p.clone());
                p
            }
        })
    }

    /// Argument `id` as a parameter fetched on demand, with a notice.
    fn fetch(&self, id: usize) -> Result<Option<Datum>> {
        self.notice(format!("fetch ${id}"));
        Ok(self.args.get(id - 1).cloned().flatten())
    }

    /// `resolve_fetch SQL`: `resolve` with the arguments fetched by id.
    fn resolve_fetch(&self, sql: &str) -> Result<Out> {
        let plan = self.resolved(sql, ParseMode::Default)?;
        let fetch = |id| self.fetch(id);
        let r = self
            .cx
            .execute_plan(&plan, Params::Fetch(&fetch), self.read_only(), 0)?;
        Ok(Out::Rows(r))
    }

    /// `simple EXPR`: a simple expression's value (arguments fetched by
    /// id) cast to the result type.
    fn simple(&self, expr: &str) -> Result<Out> {
        let plan = self.resolved(expr, ParseMode::Expr)?;
        if !plan.simple {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "testpl expression is not simple"
            ));
        }
        let fetch = |id: usize| Ok(self.args.get(id - 1).cloned().flatten());
        let v = self
            .cx
            .eval_simple(&plan, Params::Fetch(&fetch), self.read_only())?;
        let c = &plan.columns.as_ref().expect("a simple plan's column")[0];
        let v = self
            .cx
            .cast(v, c.typid, c.typmod, self.cx.result_type(), -1)?;
        Ok(Out::Return(Return::Value(v)))
    }
}

/// `simple_loop N EXPR`: `simple EXPR` N times (the eval_simple hot path
/// of a PL/pgSQL loop); the last value.
fn simple_loop(r: &Run, rest: &str) -> Result<Out> {
    let (n, expr) = split(rest);
    let n: u64 = n.parse().unwrap_or(0);
    let plan = r.resolved(expr, ParseMode::Expr)?;
    let fetch = |id: usize| Ok(r.args.get(id - 1).cloned().flatten());
    let mut v = None;
    for _ in 0..n {
        v =
            r.cx.eval_simple(&plan, Params::Fetch(&fetch), r.read_only())?;
    }
    Ok(Out::Return(Return::Value(v)))
}

/// `cast`: argument 1 as the result type with typmod argument 2 (-1 if
/// none).
fn cast(r: &Run, _: &str) -> Result<Out> {
    let from = r.params()[0].0;
    let typmod = match r.arg_text(1)? {
        Some(t) => t.parse().unwrap_or(-1),
        None => -1,
    };
    let v = r.args[0].clone();
    let v = r.cx.cast(v, from, -1, r.cx.result_type(), typmod)?;
    Ok(Out::Return(Return::Value(v)))
}

/// `execute SQL`: run it one statement at a time with the arguments as
/// `$n` (PL/pgSQL's EXECUTE), each statement's plan as a notice;
/// transaction commands refused.
fn execute(r: &Run, sql: &str) -> Result<Out> {
    let mut check = |p: &Plan| {
        r.notice(format!(
            "{:?}, tag {}, returns tuples {}",
            p.kind, p.tag, p.returns_tuples
        ));
        if p.kind == ext::lang::PlanKind::Transaction {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "EXECUTE of transaction commands is not implemented"
            ));
        }
        Ok(())
    };
    let q =
        r.cx.execute_oneshot(sql, &r.params(), r.read_only(), 0, &mut check)?;
    Ok(Out::Rows(q))
}

/// `commit [and chain]` / `rollback [and chain]` (plpython's
/// `plpy.commit()`, PL/pgSQL's COMMIT).
fn end_xact(r: &Run, commit: bool, rest: &str) -> Result<Out> {
    r.cx.end_transaction(commit, rest.eq_ignore_ascii_case("and chain"))?;
    Ok(Out::Nothing)
}

/// `cursor_loop commit|rollback|alternate QUERY ;; BODY`: for each row of
/// QUERY (a pinned cursor, as PL/pgSQL's FOR and plpython's
/// `plpy.cursor` loops), run BODY with the row's first value as `$1`,
/// then commit, roll back, or commit when that value is even and roll
/// back when odd. On error the cursor is closed (plpython's cursor
/// object going away).
fn cursor_loop(r: &Run, rest: &str) -> Result<Out> {
    let (action, rest) = split(rest);
    let (query, body) = rest.split_once(";;").unwrap_or((rest, ""));
    let cx = r.cx;
    let plan = cx.prepare(query, &[])?;
    let c = cx.cursor_open(&plan, Params::Values(&[]), r.read_only(), None, None)?;
    cx.cursor_pin(&c, true)?;
    let run = || -> Result<()> {
        loop {
            let q = cx.cursor_fetch(&c, FetchDirection::Forward, 1)?;
            let Some(row) = q.rows.first() else {
                return Ok(());
            };
            let typ = q.columns[0].typid;
            cx.query(body, &[(typ, row[0].clone())], false, 0)?;
            let commit = match action {
                "commit" => true,
                "rollback" => false,
                _ => {
                    q.text(cx, 0, 0)?
                        .and_then(|v| v.parse::<i64>().ok())
                        .unwrap_or(0)
                        % 2
                        == 0
                }
            };
            cx.end_transaction(commit, false)?;
        }
    };
    let res = run();
    let unpinned = cx.cursor_pin(&c, false);
    let closed = cx.cursor_close(c);
    res.and(unpinned).and(closed)?;
    Ok(Out::Nothing)
}

/// plpython_transaction's commit inside a subtransaction (refused); the
/// host rolls the subtransaction back.
fn subxact_commit(r: &Run, _: &str) -> Result<Out> {
    let _s = r.cx.begin_subxact()?;
    r.cx.end_transaction(true, false)?;
    Ok(Out::Nothing)
}

/// What type `t` (with `typmod`) is, as a notice.
fn type_notice(r: &Run, name: &str, t: Oid, typmod: i32) -> Result<Out> {
    let cx = r.cx;
    let i = cx.type_info(t)?;
    let fmt = |t: Oid| match t {
        0 => "-".to_string(),
        t => cx.format_type(t, -1),
    };
    r.notice(format!(
        "{name}: {} typtype {} len {} byval {} element {} array {} base {}",
        cx.format_type(t, typmod),
        i.typtype as char,
        i.len,
        i.byval,
        fmt(i.element),
        fmt(i.array),
        fmt(i.base),
    ));
    if cx.type_info(i.base)?.relid != 0 {
        for a in cx.type_columns(t)? {
            r.notice(match a.dropped {
                true => "  (dropped)".to_string(),
                false => format!(
                    "  {} {} collation {}",
                    a.name,
                    cx.format_type(a.typid, a.typmod),
                    a.collation
                ),
            });
        }
    }
    Ok(Out::Nothing)
}

/// `cursor_named NAME|- scroll|noscroll|default SQL`: open a cursor
/// (`-`: auto-named) with the arguments as `$n`; its name.
fn cursor_named(r: &Run, rest: &str) -> Result<Out> {
    let (name, rest) = split(rest);
    let (opt, sql) = split(rest);
    let scroll = match opt {
        "scroll" => Some(true),
        "noscroll" => Some(false),
        _ => None,
    };
    let types: Vec<Oid> = r.params().iter().map(|p| p.0).collect();
    let plan = r.cx.prepare(sql, &types)?;
    let name = (name != "-").then_some(name);
    let c =
        r.cx.cursor_open(&plan, Params::Values(r.args), r.read_only(), name, scroll)?;
    r.value_text(&c.name)
}

/// A FETCH direction as PL/pgSQL's grammar has it (`next`, `prior`,
/// `first`, `last`, `absolute N`, `relative N`, `forward N|all`,
/// `backward N|all`).
fn direction(words: &str) -> Result<(FetchDirection, i64)> {
    use FetchDirection as D;
    let (w, n) = split(words);
    let n = || match n {
        "all" => Ok(ext::lang::FETCH_ALL),
        n => n.parse::<i64>().map_err(|_| {
            error!(
                sqlstate::SYNTAX_ERROR,
                "testpl cursor count \"%s\" is not a number", n
            )
        }),
    };
    Ok(match w {
        "next" => (D::Forward, 1),
        "prior" => (D::Backward, 1),
        "first" => (D::Absolute, 1),
        "last" => (D::Absolute, -1),
        "absolute" => (D::Absolute, n()?),
        "relative" => (D::Relative, n()?),
        "forward" => (D::Forward, n()?),
        "backward" => (D::Backward, n()?),
        _ => return Err(no_command(w)),
    })
}

/// `cursor_fetch NAME DIRECTION`: the rows' first values as a notice.
fn cursor_fetch(r: &Run, rest: &str) -> Result<Out> {
    let (name, dir) = split(rest);
    let (d, n) = direction(dir)?;
    let c = ext::lang::Cursor { name: name.into() };
    let q = r.cx.cursor_fetch(&c, d, n)?;
    let vals = (0..q.rows.len())
        .map(|i| Ok(q.text(r.cx, i, 0)?.unwrap_or_else(|| "NULL".into())))
        .collect::<Result<Vec<_>>>()?;
    r.notice(format!("fetch {dir}: [{}]", vals.join(", ")));
    Ok(Out::Nothing)
}

/// `cursor_move NAME DIRECTION`: how many rows it passed, as a notice.
fn cursor_move(r: &Run, rest: &str) -> Result<Out> {
    let (name, dir) = split(rest);
    let (d, n) = direction(dir)?;
    let c = ext::lang::Cursor { name: name.into() };
    let moved = r.cx.cursor_move(&c, d, n)?;
    r.notice(format!("move {dir}: {moved}"));
    Ok(Out::Nothing)
}

/// `describe SQL`: what [`Cx::prepare_with`]'s plan of it is, as notices.
fn describe(r: &Run, sql: &str) -> Result<Out> {
    let p = r.prepare_with(sql, ParseMode::Default)?;
    let cols: Vec<String> = (p.columns.iter().flatten())
        .map(|c| format!("{} {}", c.name, r.cx.format_type(c.typid, c.typmod)))
        .collect();
    let kind = match &p.kind {
        ext::lang::PlanKind::Call { proc, out_args } => {
            // (24: regproc)
            let name = r.cx.type_output(24, &Datum::from_oid(*proc))?;
            format!("Call {name} out_args {out_args:?}")
        }
        k => format!("{k:?}"),
    };
    r.notice(format!(
        "{kind}, tag {}, simple {}, returns tuples {}, params {:?}",
        p.tag, p.simple, p.returns_tuples, p.types
    ));
    if p.columns.is_some() {
        r.notice(format!("columns: {}", cols.join(", ")));
    }
    Ok(Out::Nothing)
}

/// Run `body` in a subtransaction: committed if it succeeds, else rolled
/// back and its error returned (plpython's `with plpy.subtransaction()`).
fn in_subxact<T>(cx: &dyn Cx, body: impl FnOnce() -> Result<T>) -> Result<T> {
    let s = cx.begin_subxact()?;
    match body() {
        Ok(v) => {
            cx.commit_subxact(s)?;
            Ok(v)
        }
        Err(e) => {
            cx.rollback_subxact(s)?;
            Err(e)
        }
    }
}

/// plpython_subtransaction's `subtransaction_ctx_test(what_error)`.
fn subxact_ctx(r: &Run, _: &str) -> Result<Out> {
    let what = r.arg_text(0)?;
    in_subxact(r.cx, || {
        r.query("INSERT INTO subtransaction_tbl VALUES (1)")?;
        r.query("INSERT INTO subtransaction_tbl VALUES (2)")?;
        match what.as_deref() {
            Some("SPI") => {
                r.query("INSERT INTO subtransaction_tbl VALUES ('oops')")?;
            }
            Some("language") => {
                return Err(error!(
                    sqlstate::RAISE_EXCEPTION,
                    "%s", "language exception"
                ));
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(Out::Return(Return::Value(None)))
}

/// plpython_subtransaction's `subtransaction_nested_test(swallow)`.
fn subxact_nested(r: &Run, _: &str) -> Result<Out> {
    let swallow = r.arg_text(0)?.as_deref() == Some("t");
    r.query("INSERT INTO subtransaction_tbl VALUES (1)")?;
    in_subxact(r.cx, || {
        r.query("INSERT INTO subtransaction_tbl VALUES (2)")?;
        let inner = in_subxact(r.cx, || {
            r.query("INSERT INTO subtransaction_tbl VALUES (3)")?;
            r.query("error")
        });
        match inner {
            Err(e) if swallow => r.notice(format!("Swallowed {}", e.message.render())),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        Ok(())
    })?;
    r.value_text("ok")
}

/// plpython_subtransaction's `subtransaction_enter_without_exit`: the
/// host rolls back what the call leaves open.
fn subxact_unclosed(r: &Run, _: &str) -> Result<Out> {
    let s = r.cx.begin_subxact()?;
    r.query("INSERT INTO subtransaction_tbl VALUES (100)")?;
    let _: SubXact = s; // never ended
    r.cx.notice(report!(
        Warning,
        sqlstate::WARNING,
        "forcibly aborting a subtransaction that has not been exited"
    ));
    Ok(Out::Return(Return::Value(None)))
}

/// Ending an outer subtransaction before the inner one is an error.
fn subxact_wrong_order(r: &Run, _: &str) -> Result<Out> {
    let outer = r.cx.begin_subxact()?;
    let _inner = r.cx.begin_subxact()?;
    r.cx.commit_subxact(outer)?;
    Ok(Out::Return(Return::Value(None)))
}

/// plpython_error's `specific_exception`: run SQL in a subtransaction and
/// report its error instead of failing.
fn catch(r: &Run, sql: &str) -> Result<Out> {
    match in_subxact(r.cx, || r.query(sql)) {
        Ok(q) => r.value_text(&format!("ok: {} rows", q.processed)),
        Err(e) => {
            r.notice(format!(
                "caught {}: {}",
                e.code.as_str(),
                e.message.render()
            ));
            r.value_text("caught")
        }
    }
}

/// plpython_ereport: `plpy.error(message, detail=, hint=, sqlstate=)` from
/// the arguments.
fn raise_full(r: &Run, _: &str) -> Result<Out> {
    let msg = r.arg_text(0)?.unwrap_or_default();
    let mut e = error!(sqlstate::RAISE_EXCEPTION, "%s", msg);
    if let Some(d) = r.arg_text(1)? {
        e = e.detail("%s", args![d]);
    }
    if let Some(h) = r.arg_text(2)? {
        e = e.hint("%s", args![h]);
    }
    if let Some(s) = r.arg_text(3)?.filter(|s| s.len() == 5) {
        let b = s.as_bytes();
        e.code = SqlState([b[0], b[1], b[2], b[3], b[4]]);
    }
    Err(e)
}

/// plpython_global: `GD[key] = value`.
fn gd_set(r: &Run, _: &str) -> Result<Out> {
    let (k, v) = (r.arg_text(0)?, r.arg_text(1)?);
    let st = session_state::<State>(r.cx, "testpl")?;
    st.borrow_mut()
        .gd
        .insert(k.unwrap_or_default(), v.unwrap_or_default());
    Ok(Out::Return(Return::Value(None)))
}

/// plpython_global: `GD.get(key)`.
fn gd_get(r: &Run, _: &str) -> Result<Out> {
    let k = r.arg_text(0)?.unwrap_or_default();
    let st = session_state::<State>(r.cx, "testpl")?;
    let v = st.borrow().gd.get(&k).cloned();
    match v {
        Some(v) => r.value_text(&v),
        None => Ok(Out::Return(Return::Value(None))),
    }
}

/// plpython_global: `SD["calls"] += 1`, per function.
fn sd_calls(r: &Run, _: &str) -> Result<Out> {
    let st = session_state::<State>(r.cx, "testpl")?;
    let oid = r.f.map_or(0, |f| f.oid);
    let n = {
        let mut st = st.borrow_mut();
        let n = st.calls.entry(oid).or_insert(0);
        *n += 1;
        *n
    };
    r.value_int(n)
}

/// bool_plperl: how each argument looks in the language.
fn show_args(r: &Run, _: &str) -> Result<Out> {
    for i in 0..r.args.len() {
        r.notice(format!("arg {}: {:?}", i + 1, r.arg(i)?));
    }
    Ok(Out::Return(Return::Value(None)))
}

/// bool_plperl: return the language's `true`, through the result type's
/// to-SQL transform if the function has one, else as text.
fn ret_bool(r: &Run, _: &str) -> Result<Out> {
    let v = Val::Bool(true);
    let rt = r.cx.result_type();
    if let Some(to) = r.cx.transform(rt)?.and_then(|t| t.to_sql) {
        return Ok(Out::Return(Return::Value(Some(to(r.cx, &v)?))));
    }
    let d = r.cx.type_input(rt, "true", -1)?;
    Ok(Out::Return(Return::Value(Some(d))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies() {
        let src = "-- comment\nquery SELECT 1\n\n  notice hi there\n";
        let l: Vec<_> = lines(src).map(|(n, l)| (n, split(l))).collect();
        assert_eq!(l, [(1, ("query", "SELECT 1")), (3, ("notice", "hi there"))]);
        assert!(known("subxact_ctx") && known("elog") && !known("nope"));
    }
}
