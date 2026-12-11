//! Procedural languages (`CREATE LANGUAGE ... HANDLER ... INLINE ...
//! VALIDATOR ...`, fmgr's call handlers): a [`Language`] registered as
//! [`Function::Language`](crate::Function::Language) under the symbols of
//! its handler, inline handler and validator. The host resolves each
//! entry point through its own `pg_language` column (`lanplcallfoid`,
//! `laninline`, `lanvalidator`), so a language without `INLINE` has no DO.
//!
//! What a language does with the [`Cx`] besides the usual (type I/O,
//! records, notices): queries ([`Cx::query`], kept plans
//! [`Cx::prepare`]/[`Cx::execute_plan`], plans whose names resolve to the
//! language's variables [`Cx::prepare_with`], run with values fetched on
//! demand [`Params::Fetch`], simple expressions [`Cx::eval_simple`],
//! dynamic SQL [`Cx::execute_oneshot`], cursors [`Cx::cursor_open`]),
//! casts ([`Cx::cast`]), CONTEXT lines ([`Cx::push_error_context`]),
//! subtransactions ([`Cx::begin_subxact`]), transforms ([`Cx::transform`])
//! and its per-session state ([`session_state`]: the interpreter, cached
//! code, plpython's `GD`/`SD`; no global state in the server).

use crate::{Column, Cx, Datum, Oid, Result, Rows, TriggerData, error, sqlstate};
use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

/// How a parameter is passed (`proargmodes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgMode {
    In,
    Out,
    InOut,
    Variadic,
    /// A `RETURNS TABLE` column (an output).
    Table,
}

impl ArgMode {
    /// The caller passes it (IN, INOUT, VARIADIC).
    pub fn is_input(self) -> bool {
        matches!(self, ArgMode::In | ArgMode::InOut | ArgMode::Variadic)
    }
    /// The function returns it (OUT, INOUT, TABLE).
    pub fn is_output(self) -> bool {
        matches!(self, ArgMode::Out | ArgMode::InOut | ArgMode::Table)
    }
}

/// One parameter of a [`Proc`].
#[derive(Clone, Debug, PartialEq)]
pub struct ProcArg {
    /// `proargnames` (`None`: unnamed).
    pub name: Option<String>,
    pub typid: Oid,
    pub mode: ArgMode,
}

/// `provolatile`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Volatility {
    Immutable,
    Stable,
    Volatile,
}

/// The function being called, validated or fired as a trigger: its
/// `pg_proc` row as the language needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub oid: Oid,
    pub name: String,
    /// The schema's name.
    pub schema: String,
    /// `prosrc`: the code.
    pub source: String,
    /// Every parameter in order, outputs included (`proallargtypes`, else
    /// `proargtypes`). The call's arguments are the inputs, in order.
    pub args: Vec<ProcArg>,
    /// The declared result type (`record` with OUT parameters; the call's
    /// resolved one is [`Cx::result_type`], its columns
    /// [`Cx::result_columns`]).
    pub rettype: Oid,
    /// `SETOF` (and `RETURNS TABLE`).
    pub retset: bool,
    pub volatility: Volatility,
    pub strict: bool,
    /// A procedure (`CALL`): returns its INOUT/OUT values as one row, or
    /// nothing.
    pub procedure: bool,
    /// `SECURITY DEFINER` (the host already runs it as the owner).
    pub security_definer: bool,
    /// `TRANSFORM FOR TYPE ...` (`protrftypes`); see [`Cx::transform`].
    pub transforms: Vec<Oid>,
}

impl Proc {
    /// The parameters the caller passes, in argument order.
    pub fn inputs(&self) -> impl Iterator<Item = &ProcArg> {
        self.args.iter().filter(|a| a.mode.is_input())
    }
    /// The parameters returned (OUT, INOUT, TABLE).
    pub fn outputs(&self) -> impl Iterator<Item = &ProcArg> {
        self.args.iter().filter(|a| a.mode.is_output())
    }
    /// Its queries should run read-only (`fn_readonly`: not volatile).
    pub fn read_only(&self) -> bool {
        self.volatility != Volatility::Volatile
    }
}

/// What a call returns.
pub enum Return {
    /// One value (`None`: NULL), a composite one as a datum ([`Cx::form`]).
    /// A `void` function returns `Value(None)` or anything; a procedure
    /// without outputs `Value(None)`.
    Value(Option<Datum>),
    /// A row-typed result (a composite type, OUT parameters, a procedure's
    /// INOUT values) as one value per result column ([`Cx::result_columns`]).
    Row(Vec<Option<Datum>>),
    /// A set (`SETOF`): per row, the columns of a row-typed result (a
    /// composite type or a domain over one, `record`, OUT parameters),
    /// else the one value.
    Set(Rows),
}

/// What an event trigger function is called with (`EventTriggerData`).
pub struct EventTriggerData<'a> {
    /// `ddl_command_start`, `ddl_command_end`, `sql_drop`, `table_rewrite`.
    pub event: &'a str,
    /// The command tag (`CREATE TABLE`).
    pub tag: &'a str,
}

/// A procedural language's entry points.
pub trait Language: Send + Sync {
    /// The call handler: run function `f` with its input arguments.
    fn call(&self, cx: &dyn Cx, f: &Proc, args: &[Option<Datum>]) -> Result<Return>;
    /// The call handler for a trigger function: the row to use (one value
    /// per [`TriggerData::columns`]), `None` to skip the operation (ignored
    /// for AFTER and statement triggers).
    fn trigger(&self, cx: &dyn Cx, f: &Proc, t: &TriggerData)
    -> Result<Option<Vec<Option<Datum>>>>;
    /// The call handler for an event trigger function.
    fn event_trigger(&self, cx: &dyn Cx, f: &Proc, e: &EventTriggerData) -> Result<()>;
    /// The inline handler: run a DO block's code.
    fn inline(&self, cx: &dyn Cx, source: &str) -> Result<()>;
    /// The validator, at CREATE FUNCTION (`check_function_bodies` is the
    /// language's to read, as upstream's validators do).
    fn validate(&self, cx: &dyn Cx, f: &Proc) -> Result<()> {
        let _ = (cx, f);
        Ok(())
    }
}

/// A kept plan ([`Cx::prepare`], [`Cx::prepare_with`]): usable for the
/// rest of the session (before each run the host locks its relations and
/// plans it again if the catalogs it used changed, committed DDL of other
/// sessions included). What it is describes its last statement.
#[derive(Clone)]
pub struct Plan {
    /// Its parameter types. With a [`Resolver`]: the type of each
    /// [`ParamRef::id`] it handed out, at `id - 1` (0: an id not used).
    pub types: Vec<Oid>,
    /// Its result columns, if it returns rows and they are known before
    /// it runs.
    pub columns: Option<Vec<Column>>,
    /// It returns rows: [`Plan::columns`], or EXPLAIN, SHOW, FETCH
    /// (`SPI_is_cursor_plan`'s result descriptor; PL/pgSQL's "query does
    /// not return tuples").
    pub returns_tuples: bool,
    pub kind: PlanKind,
    /// `CreateCommandTag` (`SELECT`, `CREATE TABLE`, `COMMIT`, ...).
    pub tag: String,
    /// `exec_simple_check_plan`: one SELECT of one expression without a
    /// table, subquery, aggregate, window or set-returning function.
    pub simple: bool,
    host: Rc<dyn Any>,
}

/// What a [`Plan`]'s statement is (`SPI_OK_*`, `CallStmt`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanKind {
    Select,
    Insert,
    Update,
    Delete,
    Merge,
    /// A utility statement (SELECT INTO and CREATE TABLE AS included).
    Utility,
    /// BEGIN, COMMIT, ROLLBACK, SAVEPOINT, ... (`TransactionStmt`).
    Transaction,
    /// `CALL` of procedure `proc`: per OUT and INOUT parameter, in order,
    /// the [`ParamRef::id`] its argument is (`None`: not a plain
    /// variable; `CallStmt.outargs`).
    Call {
        proc: Oid,
        out_args: Vec<Option<usize>>,
    },
}

/// How [`Cx::prepare_with`] parses the text (`RawParseMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseMode {
    /// Statements.
    Default,
    /// A PL/pgSQL expression: a SELECT target list and the rest of a
    /// SELECT, without the `SELECT`.
    Expr,
    /// A PL/pgSQL assignment `a := ...`, `a.b := ...`, `a.b.c := ...`.
    Assign1,
    Assign2,
    Assign3,
}

/// A name or `$n` a [`Resolver`] resolved: parameter `$id`
/// (`PARAM_EXTERN`), its value the `id`-th of [`Cx::execute_plan`]'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParamRef {
    /// 1-based.
    pub id: usize,
    pub typid: Oid,
    pub typmod: i32,
    /// 0: the type's.
    pub collation: Oid,
}

/// Name resolution for [`Cx::prepare_with`] (`ParserSetupHook`,
/// pl_comp.c `plpgsql_parser_setup`): a column reference's names
/// (`a.b.c`, `None` for `*`) and `$n` that may be the language's
/// variables. An error a hook returns points at the reference (one with
/// position `Some(0)`: at nothing).
pub trait Resolver {
    /// `p_pre_columnref_hook`: before table columns; `Some` wins.
    fn pre_column_ref(&self, names: &[Option<&str>]) -> Result<Option<ParamRef>> {
        let _ = names;
        Ok(None)
    }
    /// `p_post_columnref_hook`: after table columns, `found` whether one
    /// matched; `Some` replaces it (the hook raises any ambiguity error).
    fn post_column_ref(&self, names: &[Option<&str>], found: bool) -> Result<Option<ParamRef>> {
        let _ = (names, found);
        Ok(None)
    }
    /// `p_paramref_hook`: `$n` (`None`: there is no such parameter).
    fn param_ref(&self, n: i32) -> Result<Option<ParamRef>> {
        let _ = n;
        Ok(None)
    }
    /// `p_queryEnv`: the columns of transition table `name` (a trigger's
    /// `REFERENCING` name), if it is one.
    fn transition_table(&self, name: &str) -> Option<Vec<Column>> {
        let _ = name;
        None
    }
}

/// The parameter values of a run of a [`Plan`].
#[derive(Clone, Copy)]
pub enum Params<'a> {
    /// `$1` first (`SPI_execute_plan`'s values).
    Values(&'a [Option<Datum>]),
    /// Fetched by [`ParamRef::id`], only those the plan uses
    /// (`ParamListInfo.paramFetch`, pl_exec.c `plpgsql_param_fetch`).
    Fetch(&'a dyn Fn(usize) -> Result<Option<Datum>>),
}

/// An open cursor ([`Cx::cursor_open`]): a portal of the session, visible
/// in `pg_cursors` under `name`. A language may name one by hand (a
/// `refcursor` value) to fetch from or close a portal it did not open.
pub struct Cursor {
    pub name: String,
}

/// Where [`Cx::cursor_fetch`] and [`Cx::cursor_move`] go
/// (`FetchDirection`): NEXT is `Forward` 1, PRIOR `Backward` 1, FIRST
/// `Absolute` 1, LAST `Absolute` -1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchDirection {
    Forward,
    Backward,
    Absolute,
    Relative,
}

/// A count of all rows (`FETCH_ALL`).
pub const FETCH_ALL: i64 = i64::MAX;

/// An open subtransaction ([`Cx::begin_subxact`]): end it with
/// [`Cx::commit_subxact`] or [`Cx::rollback_subxact`], innermost first.
/// The host rolls back what a call leaves open.
#[must_use]
pub struct SubXact(u32);

/// An error context callback ([`Cx::push_error_context`]): the error or
/// notice with the language's CONTEXT lines added.
pub type ContextFn = dyn Fn(crate::Error) -> crate::Error;

/// A pushed error context callback ([`Cx::push_error_context`]).
#[must_use]
pub struct ErrorContext(usize);

/// A from-SQL transform function: a SQL value as the language's own
/// object.
pub type FromSqlFn = fn(&dyn Cx, &Datum) -> Result<Box<dyn Any>>;
/// A to-SQL transform function: the language's object as a SQL value.
pub type ToSqlFn = fn(&dyn Cx, &dyn Any) -> Result<Datum>;

/// A transform (`pg_transform`) the called function uses, its functions
/// registered as [`Function::FromSql`](crate::Function::FromSql) and
/// [`Function::ToSql`](crate::Function::ToSql) (`None`: the transform has
/// no such function).
#[derive(Clone, Copy)]
pub struct Transform {
    pub from_sql: Option<FromSqlFn>,
    pub to_sql: Option<ToSqlFn>,
}

/// A type as [`Cx::type_info`] gives it (`pg_type`).
#[derive(Clone, Debug)]
pub struct TypeInfo {
    /// `typname`.
    pub name: String,
    /// `typnamespace`'s name.
    pub namespace: String,
    /// `typtype`: `b` base, `c` composite, `d` domain, `e` enum, `p`
    /// pseudo, `r` range, `m` multirange.
    pub typtype: u8,
    pub len: i16,
    pub byval: bool,
    /// `typstorage` (`p`: plain).
    pub storage: u8,
    /// `typalign` and `typdelim` (an array's [`Elem`](crate::array::Elem)).
    pub align: u8,
    pub delim: u8,
    /// `typisdefined` (false: a shell type).
    pub defined: bool,
    pub collation: Oid,
    /// `getBaseType`: a domain's base type (through nested domains), else
    /// the type itself.
    pub base: Oid,
    /// `typrelid`: a composite type's relation (0 otherwise).
    pub relid: Oid,
    /// `get_element_type`: an array type's element type (0: not an array).
    pub element: Oid,
    /// `typarray`: its array type (0: none).
    pub array: Oid,
    /// `get_range_subtype`: a range type's subtype (0: not a range).
    pub range_subtype: Oid,
    /// `get_multirange_range`: a multirange type's range type (0: not one).
    pub multirange_range: Oid,
}

impl TypeInfo {
    /// The type (`typ`) as an array element.
    pub fn elem(&self, typ: Oid) -> crate::array::Elem {
        crate::array::Elem {
            typ,
            len: self.len,
            byval: self.byval,
            align: self.align,
            delim: self.delim,
        }
    }
}

/// A column of a composite type ([`Cx::type_columns`]).
#[derive(Clone, Debug)]
pub struct Attribute {
    pub name: String,
    pub typid: Oid,
    pub typmod: i32,
    pub collation: Oid,
    /// `attisdropped` (its type is 0).
    pub dropped: bool,
}

/// The session's state of type `T` under `key` (made with `T::default()`
/// on first use; [`Cx::session_state`]).
pub fn session_state<T: Default + 'static>(cx: &dyn Cx, key: &str) -> Result<Rc<RefCell<T>>> {
    let any = cx.session_state(key, &mut || Rc::new(RefCell::new(T::default())))?;
    any.downcast::<RefCell<T>>().map_err(|_| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "session state \"%s\" has another type", key
        )
    })
}

// For the host.

pub(crate) fn plan(types: Vec<Oid>, columns: Option<Vec<Column>>, host: Rc<dyn Any>) -> Plan {
    Plan {
        returns_tuples: columns.is_some(),
        types,
        columns,
        kind: PlanKind::Select,
        tag: String::new(),
        simple: false,
        host,
    }
}

pub(crate) fn plan_host(p: &Plan) -> &Rc<dyn Any> {
    &p.host
}

pub(crate) fn subxact(level: u32) -> SubXact {
    SubXact(level)
}

pub(crate) fn subxact_level(s: SubXact) -> u32 {
    s.0
}

pub(crate) fn error_context(depth: usize) -> ErrorContext {
    ErrorContext(depth)
}

pub(crate) fn error_context_depth(c: ErrorContext) -> usize {
    c.0
}
