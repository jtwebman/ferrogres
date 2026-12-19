//! ALTER TABLE (tablecmds.c `AlterTable`: phase 1 checks and transforms
//! each subcommand, phase 2 runs them pass by pass, phase 3 rewrites or
//! verifies the rows), RENAME, SET SCHEMA, TRUNCATE, CREATE TABLE AS /
//! SELECT INTO (createas.c), and ON COMMIT actions. The catalog rows are
//! written by `catalog`'s tablecmds module.
//!
//! Constraints are in `constraints`. Not here yet: FOREIGN KEY and EXCLUDE,
//! identity and generated columns, recursing to inheritance children for ALTER COLUMN TYPE and
//! NOT NULL changes (an error; ADD/DROP COLUMN, RENAME and SET DEFAULT do
//! recurse), ALTER of anything but plain tables' columns
//! (views, sequences, indexes), rebuilding indexes or views that depend on
//! a changed column (an error instead), RESTART IDENTITY (no sequences).

use crate::analyze::collate::try_assign_expr_collations;
use crate::analyze::{CoercionContext, Cx, ExprKind, ParseState, not_supported, var};
use crate::exec::typeio::{Env, IoCx};
use crate::nodes::{Expr, Plan, out::node_to_string, read::string_to_node};
use crate::utility::{cook_default, creation_namespace, expr_references, reloptions};
use crate::{OnCommit, Prepared, QueryCtx};
use catalog::{CatalogSnapshot, ColumnDef, ColumnType, CreateTable};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, AlterTableType as T, CoercionForm, ConstrType, Node, ObjectType, Stmt};
use storage::{Oid, heapam};
use types::Datum;

const PG_TOAST_NAMESPACE: Oid = 99;

/// `errdetail_relkind_not_supported`.
pub(crate) fn relkind_detail(relkind: u8) -> &'static str {
    match relkind {
        b'r' => "This operation is not supported for tables.",
        b'i' => "This operation is not supported for indexes.",
        b'S' => "This operation is not supported for sequences.",
        b't' => "This operation is not supported for TOAST tables.",
        b'v' => "This operation is not supported for views.",
        b'm' => "This operation is not supported for materialized views.",
        b'c' => "This operation is not supported for composite types.",
        b'f' => "This operation is not supported for foreign tables.",
        b'p' => "This operation is not supported for partitioned tables.",
        _ => "This operation is not supported for partitioned indexes.",
    }
}

/// The `DefElem`s of a subcommand's option list.
fn def_elems(def: &Option<Node>) -> Vec<ast::DefElem> {
    match def {
        Some(Node::List(l)) => l
            .iter()
            .filter_map(|n| match n {
                Node::DefElem(d) => Some((**d).clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `aclcheck_error(ACLCHECK_NOT_OWNER, get_relkind_objtype(...))`.
pub(crate) fn not_owner(relkind: u8, name: &str) -> PgError {
    let msg = match relkind {
        b'v' => "must be owner of view %s",
        b'm' => "must be owner of materialized view %s",
        b'S' => "must be owner of sequence %s",
        b'i' | b'I' => "must be owner of index %s",
        b'f' => "must be owner of foreign table %s",
        _ => "must be owner of table %s",
    };
    PgError::new(
        errors::Severity::Error,
        sqlstate::INSUFFICIENT_PRIVILEGE,
        msg,
        errors::args![name.to_string()],
    )
}

/// `IsSystemClass`: catalogs and TOAST tables.
pub(crate) fn is_system_class(cat: &CatalogSnapshot, relid: Oid) -> bool {
    let Some(r) = cat.rel(relid) else {
        return false;
    };
    relid < storage::xact::FIRST_NORMAL_OBJECT_ID || r.relkind == b't'
}

/// The session's own temp namespace and its TOAST twin.
fn my_temp(cat: &CatalogSnapshot, ctx: &QueryCtx) -> Option<(Oid, Oid)> {
    let nsp = ctx.session.temp_namespace(ctx.xact)?;
    let toast = ctx.session.temp.get().map_or(0, |t| t.toast);
    let _ = cat;
    Some((nsp, toast))
}

/// A temporary relation of another session?
pub(crate) fn others_temp(cat: &CatalogSnapshot, ctx: &QueryCtx, relid: Oid) -> bool {
    let Some(r) = cat.rel(relid) else {
        return false;
    };
    r.relpersistence == b't'
        && my_temp(cat, ctx).is_none_or(|(n, t)| r.relnamespace != n && r.relnamespace != t)
}

/// `RangeVarGetRelidExtended` + `RangeVarCallbackForAlterRelation` (the
/// common checks of ALTER TABLE, RENAME and SET SCHEMA). `None`: missing
/// and `missing_ok` (the caller gives the NOTICE).
fn alter_target(
    cx: &Cx,
    ctx: &QueryCtx,
    rv: &ast::RangeVar,
    missing_ok: bool,
) -> Result<Option<Oid>> {
    alter_target_of(cx, ctx, rv, missing_ok, ObjectType::Table)
}

/// [`alter_target`] for `reltype` (`OBJECT_TYPE`: only composite types).
fn alter_target_of(
    cx: &Cx,
    ctx: &QueryCtx,
    rv: &ast::RangeVar,
    missing_ok: bool,
    reltype: ObjectType,
) -> Result<Option<Oid>> {
    let cat = cx.cat;
    let Some(relid) = cat.range_var_get_relid(
        cx.sp,
        rv.catalogname.as_deref(),
        rv.schemaname.as_deref(),
        &rv.relname,
        missing_ok,
    )?
    else {
        return Ok(None);
    };
    let rel = cat.rel(relid).unwrap();
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(not_owner(rel.relkind, &rv.relname));
    }
    if is_system_class(cat, relid) && !ctx.guc.guc().bool("allow_system_table_mods") {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &rv.relname
        ));
    }
    if reltype == ObjectType::Type && rel.relkind != b'c' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a composite type", &rv.relname
        ));
    }
    if reltype != ObjectType::Type && rel.relkind == b'c' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is a composite type", &rv.relname
        )
        .hint("Use ALTER TYPE instead.", vec![]));
    }
    Ok(Some(relid))
}

fn skip_notice(notices: &mut Vec<PgError>, relname: &str) {
    notices.push(report!(
        Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        "relation \"%s\" does not exist, skipping",
        relname
    ));
}

/// A plain `CatalogSnapshot` copy to chain changes from.
fn copy(cat: &CatalogSnapshot) -> CatalogSnapshot {
    CatalogSnapshot::new(cat.db, cat.rows.clone())
}

// --- running internal plans ---

/// Output and execution settings for DDL against catalogs `cat`.
pub(crate) fn ddl_io<'a>(cat: &'a CatalogSnapshot, ctx: &'a QueryCtx) -> IoCx<'a> {
    IoCx {
        cat,
        sp: ctx.search_path,
        cfg: ctx.output,
        dt: ctx.dt,
        env: Some(Env {
            guc: ctx.guc,
            session: ctx.session,
            role: ctx.role,
            superuser: ctx.superuser,
            xact: ctx.xact,
            read_only: ctx.read_only,
            cancel: ctx.cancel,
            snapshot: None,
        }),
    }
}

/// Run `plan` (no parameters, no WITH) against catalogs `cat` with a
/// fresh snapshot of the transaction: the result rows.
pub(crate) fn run_plan(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    plan: Plan,
) -> Result<Vec<Vec<Option<Datum>>>> {
    let planned = crate::plan::Planned {
        plan,
        nparams: 0,
        ctes: Vec::new(),
        nworktables: 0,
        cte_info: Vec::new(),
        cte_params: Vec::new(),
        levels: Vec::new(),
        expr_stats_denied: Vec::new(),
    };
    let snapshot = ctx.xact.snapshot();
    let io = ddl_io(cat, ctx);
    let cx = crate::exec::ExecCx::new(
        ctx.xact.cluster(),
        ctx.xact,
        &snapshot,
        io,
        ctx.cancel,
        &planned,
    );
    let mut node = crate::exec::init(&cx, &planned.plan)?;
    let mut rows = Vec::new();
    while let Some(r) = node.next(&cx)? {
        cx.check_cancel()?;
        rows.push(r);
    }
    Ok(rows)
}

/// `ConstraintImpliedByRelConstraint`: the validated CHECK constraints of
/// `relid` (plus `proven`) weakly imply every clause of `test` (Vars of
/// table 1 over `relid`'s columns).
pub(crate) fn constraint_implied_by_rel(
    cat: &CatalogSnapshot,
    relid: Oid,
    test: &[Expr],
    mut proven: Vec<Expr>,
) -> Result<bool> {
    for con in cat.constraints_of(relid) {
        if con.contype != b'c' || !con.convalidated || !con.conenforced {
            continue;
        }
        let e = string_to_node(con.conbin.as_deref().unwrap_or_default())?;
        proven.push(crate::plan::clauses::canonicalize(e));
    }
    Ok(crate::plan::indxpath::implied_by_list_w(
        cat, test, &proven, true,
    ))
}

/// `PartConstraintImpliedByRelConstraint`: also the valid NOT NULL columns.
pub(crate) fn part_constraint_implied_by_rel(
    cat: &CatalogSnapshot,
    relid: Oid,
    test: &[Expr],
) -> Result<bool> {
    let proven = (cat.columns(relid).iter())
        .filter(|a| !a.attisdropped && cat.att_not_null_valid(a))
        .map(|a| {
            Expr::NullTest(crate::nodes::NullTest {
                arg: Box::new(var(1, a.attnum, a.atttypid, a.atttypmod, a.attcollation)),
                nulltesttype: ast::NullTestType::IsNotNull,
                argisrow: false,
                location: crate::nodes::Loc(-1),
            })
        })
        .collect();
    constraint_implied_by_rel(cat, relid, test, proven)
}

/// `tlist` over every row of table `relid` (as `cat` describes it), the
/// table's columns as `Var(1, attnum)`.
pub(crate) fn scan_table(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    tlist: Vec<Expr>,
) -> Result<Vec<Vec<Option<Datum>>>> {
    let mut cols: Vec<i16> = (cat.columns(relid).iter())
        .filter(|a| !a.attisdropped)
        .map(|a| a.attnum)
        .collect();
    // a generation expression may read tableoid
    if tlist
        .iter()
        .any(|e| e.vars().iter().any(|v| v.varattno == -6))
    {
        cols.push(-6);
    }
    let child = Plan::SeqScan {
        parallel: 0,
        scanrelid: 1,
        relid,
        cols,
        qual_only: 0,
        qual: Vec::new(),
        sample: None,
        fdw: None,
    };
    run_plan(
        cat,
        ctx,
        Plan::Result {
            tlist,
            qual: Vec::new(),
            child: Some(Box::new(child)),
        },
    )
}

/// `contain_volatile_functions` for one expression.
pub(crate) fn is_volatile(cat: &CatalogSnapshot, e: &Expr) -> bool {
    let f = match e {
        Expr::Func(f) => f.funcid,
        Expr::Op(o) => o.opfuncid,
        Expr::NextValue(_) => return true,
        _ => 0,
    };
    // defaults are filled in at execution here, upstream's parser already has them
    let defaults_volatile = match e {
        Expr::Func(fe) => cat.proc(f).is_some_and(|p| {
            let n = p.pronargs as usize;
            n > fe.args.len()
                && crate::exec::expr::function_defaults(cat, f, fe.args.len()..n)
                    .is_ok_and(|d| d.iter().any(|d| is_volatile(cat, d)))
        }),
        _ => false,
    };
    (f != 0 && cat.proc(f).is_some_and(|p| p.provolatile == b'v'))
        || defaults_volatile
        || e.children().into_iter().any(|c| is_volatile(cat, c))
}

/// The column of a Var of table 1.
fn column_var(cat: &CatalogSnapshot, relid: Oid, attnum: i16) -> Expr {
    let a = cat.attribute(relid, attnum).unwrap();
    var(1, attnum, a.atttypid, a.atttypmod, a.attcollation)
}

/// `strip_implicit_coercions` (top level only).
fn strip_implicit(e: Expr) -> Expr {
    match e {
        Expr::Func(f) if f.funcformat == CoercionForm::ImplicitCast && !f.args.is_empty() => {
            strip_implicit(f.args.into_iter().next().unwrap())
        }
        Expr::Relabel(r) if r.relabelformat == CoercionForm::ImplicitCast => strip_implicit(*r.arg),
        Expr::CoerceViaIO(r) if r.coerceformat == CoercionForm::ImplicitCast => {
            strip_implicit(*r.arg)
        }
        Expr::ArrayCoerce(r) if r.coerceformat == CoercionForm::ImplicitCast => {
            strip_implicit(*r.arg)
        }
        e => e,
    }
}

/// `ATColumnChangeRequiresRewrite`: the transform expression keeps the
/// column's stored form (a plain column, a relabel, or a length or
/// precision change numeric_support / varchar_support simplify away,
/// given the column's old typmod).
// ponytail: no other support functions (the timestamp ones).
fn requires_rewrite(
    cat: &CatalogSnapshot,
    tz: &types::datetime::tz::Tz,
    e: &Expr,
    attnum: i16,
    old: i32,
) -> bool {
    match e {
        Expr::Var(v) => v.varattno != attnum,
        Expr::Relabel(r) => requires_rewrite(cat, tz, &r.arg, attnum, old),
        // TimestampTimestampTzRequiresRewrite
        Expr::Func(f)
            if f.args.len() == 1
                && cat.proc(f.funcid).is_some_and(|p| {
                    matches!(
                        p.prosrc.as_str(),
                        "timestamptz_timestamp" | "timestamp_timestamptz"
                    )
                }) =>
        {
            tz.fixed_offset() != Some(0) || requires_rewrite(cat, tz, &f.args[0], attnum, old)
        }
        Expr::Func(f) if f.args.len() >= 2 => {
            let (Some(p), Expr::Var(v), Expr::Const(c)) =
                (cat.proc(f.funcid), &f.args[0], &f.args[1])
            else {
                return true;
            };
            let Some(new) = c.value.as_ref().map(|d| d.as_i32()) else {
                return true;
            };
            if p.prosupport == 0 || v.varattno != attnum {
                return true;
            }
            let ok = match p.proname.as_str() {
                // is_valid_numeric_typmod, numeric_typmod_precision/scale
                "numeric" => {
                    let valid = |t: i32| t >= 4;
                    let prec = |t: i32| ((t - 4) >> 16) & 0xffff;
                    let scale = |t: i32| (((t - 4) & 0x7ff) ^ 0x400) - 0x400;
                    !valid(new)
                        || (valid(old) && scale(new) == scale(old) && prec(new) >= prec(old))
                }
                "varchar" => new < 0 || (old >= 0 && old <= new),
                _ => false,
            };
            !ok
        }
        _ => true,
    }
}

// --- ALTER TABLE ---

pub(crate) mod altertable;
pub(crate) use altertable::check_of_type;
mod rebuild;

/// One phase-2 work item (`AlterTableCmd` after phase 1).
enum Work<'a> {
    /// ALTER COLUMN SET/RESET (n_distinct = ...).
    AttOptions(&'a str, Vec<ast::DefElem>, bool),
    /// ALTER FOREIGN TABLE ... OPTIONS (...).
    FdwOptions(Vec<ast::DefElem>),
    /// ALTER FOREIGN TABLE ... ALTER COLUMN ... OPTIONS (...).
    ColumnFdwOptions(&'a str, Vec<ast::DefElem>),
    AddColumn {
        def: &'a ast::ColumnDef,
        if_not_exists: bool,
    },
    /// The NOT NULL a column definition or `ADD CONSTRAINT ... NOT NULL`
    /// asked for; `name` given, else chosen.
    AddNotNull {
        col: String,
        name: Option<String>,
        /// SET NOT NULL or ADD CONSTRAINT: the children get it too
        /// (inherited), unless ONLY.
        propagate: bool,
        /// SET NOT NULL: ONLY on a table with children makes it NO
        /// INHERIT (ADD CONSTRAINT refuses).
        set: bool,
        /// For a PRIMARY KEY (`ATPrepAddPrimaryKey`): the children get it
        /// even with ONLY.
        pk: bool,
        /// ADD CONSTRAINT ... NOT VALID: no scan, `convalidated` false.
        not_valid: bool,
    },
    /// ALTER TYPE creates a statistics object again.
    ReAddStatistics(crate::statscmds::Rebuild),
    /// ALTER TYPE makes an index or constraint again.
    ReAdd(rebuild::ReAdd),
    /// ADD PRIMARY KEY's column `col`: queue its NOT NULL constraint if it
    /// has none by now (`ATPrepAddPrimaryKey`; `inh`: not ONLY).
    PkNotNull {
        col: String,
        inh: bool,
    },
    /// ALTER TYPE re-adds a column's NOT NULL constraint by name.
    ReAddNotNull {
        attnum: i16,
        name: String,
        comment: Option<String>,
    },
    Default {
        col: &'a str,
        raw: Option<&'a Node>,
    },
    DropNotNull(&'a str),
    /// ALTER COLUMN SET EXPRESSION.
    SetExpression {
        col: &'a str,
        raw: &'a Node,
    },
    /// ALTER COLUMN DROP EXPRESSION.
    DropExpression {
        col: &'a str,
        missing_ok: bool,
    },
    DropColumn {
        col: &'a str,
        missing_ok: bool,
        cascade: bool,
    },
    AlterType {
        col: &'a str,
        def: &'a ast::ColumnDef,
        attnum: i16,
        t: ColumnType,
        /// The new value from the old row (`Var(1, n)`s of the old table).
        transform: Expr,
    },
    Owner(Oid),
    /// ADD CONSTRAINT CHECK.
    AddCheck(ast::Constraint),
    /// The index of an ADD PRIMARY KEY or UNIQUE.
    AddIndex(ast::IndexStmt),
    /// ADD PRIMARY KEY or UNIQUE USING INDEX.
    UsingIndex(ast::Constraint, Oid),
    /// ADD FOREIGN KEY (or a new column's REFERENCES).
    AddForeignKey(ast::Constraint),
    DropConstraint {
        name: &'a str,
        missing_ok: bool,
        cascade: bool,
    },
    ValidateConstraint(&'a str),
    /// INHERIT (`true`) or NO INHERIT of this parent.
    Inherit(&'a ast::RangeVar, bool),
    Options {
        defs: Vec<ast::DefElem>,
        reset: bool,
    },
    /// ENABLE/DISABLE TRIGGER: one by name, or all (user ones only with
    /// `skip_system`), to `tgenabled` `fires`.
    Trigger {
        name: Option<&'a str>,
        fires: u8,
        skip_system: bool,
    },
    /// [NO] FORCE / ENABLE / DISABLE ROW LEVEL SECURITY
    /// (`ATExecSetRowSecurity`, `ATExecForceNoForceRowSecurity`).
    RowSecurity {
        force: bool,
        on: bool,
    },
    /// ENABLE/DISABLE RULE: `ev_enabled` `fires`.
    Rule {
        name: &'a str,
        fires: u8,
    },
    /// ATTACH PARTITION (`true`) or DETACH PARTITION.
    Partition(&'a ast::PartitionCmd, T),
    AlterConstraint(&'a ast::ATAlterConstraint),
    ReplicaIdentity(&'a ast::ReplicaIdentityStmt),
    ColumnOption(altertable::ColOpt<'a>),
    /// CLUSTER ON index / SET WITHOUT CLUSTER.
    ClusterOn(Option<&'a str>),
    AddOf(&'a ast::TypeName),
    DropOf,
    /// `relam`: catalog only for a partitioned table, else a rewrite.
    SetAccessMethod(Oid),
    /// SET LOGGED (`b'p'`) or SET UNLOGGED (`b'u'`).
    SetPersistence(u8),
    Nothing,
}

/// ALTER TABLE's state across passes (`AlteredTableInfo`).
struct Altered<'a> {
    relid: Oid,
    relname: String,
    /// The catalogs before the statement (what the old rows look like).
    old: &'a CatalogSnapshot,
    cur: CatalogSnapshot,
    rewrite: bool,
    /// `AT_REWRITE_*` bits, for the table_rewrite event.
    rewrite_reason: i32,
    verify_not_null: bool,
    /// New column values for phase 3: (attnum, expression on the old row).
    newvals: Vec<(i16, Expr)>,
    /// Commands go on to inheritance children (no ONLY).
    recurse: bool,
    /// This table is a child the parent's command recursed to.
    recursing: bool,
    /// New CHECK constraints the rows of a table must satisfy.
    verify: Vec<(Oid, String, Expr)>,
    /// New FOREIGN KEY constraints the rows must satisfy.
    verify_fks: Vec<Oid>,
    /// The stored generated columns among `newvals`: their expressions read
    /// the new row, so other changed columns are substituted in.
    gen_attnums: Vec<i16>,
    /// The lock level the statement took (AlterTableGetLockLevel).
    lockmode: i32,
    /// SET TABLESPACE: moved in phase 3.
    new_tablespace: Option<Oid>,
    /// Statistics objects ALTER COLUMN TYPE drops and creates again.
    stats_rebuild: Vec<crate::statscmds::Rebuild>,
    /// Indexes and constraints it drops and creates again.
    rebuild: rebuild::Remembered,
}

/// `alter_table_type_to_string`.
fn cmd_name(t: T) -> &'static str {
    match t {
        T::AddColumn => "ADD COLUMN",
        T::GenericOptions => "OPTIONS",
        T::AlterColumnGenericOptions => "ALTER COLUMN ... OPTIONS",
        T::ColumnDefault => "ALTER COLUMN ... SET DEFAULT",
        T::DropNotNull => "ALTER COLUMN ... DROP NOT NULL",
        T::SetNotNull => "ALTER COLUMN ... SET NOT NULL",
        T::DropColumn => "DROP COLUMN",
        T::AlterColumnType => "ALTER COLUMN ... SET DATA TYPE",
        T::ChangeOwner => "OWNER TO",
        T::SetRelOptions => "SET",
        T::ResetRelOptions => "RESET",
        T::AddConstraint => "ADD CONSTRAINT",
        T::DropConstraint => "DROP CONSTRAINT",
        T::ValidateConstraint => "VALIDATE CONSTRAINT",
        T::AlterConstraint => "ALTER CONSTRAINT",
        T::ReplicaIdentity => "REPLICA IDENTITY",
        T::SetOptions => "ALTER COLUMN ... SET",
        T::ResetOptions => "ALTER COLUMN ... RESET",
        T::SetStatistics => "ALTER COLUMN ... SET STATISTICS",
        T::SetStorage => "ALTER COLUMN ... SET STORAGE",
        T::SetCompression => "ALTER COLUMN ... SET COMPRESSION",
        T::ClusterOn => "CLUSTER ON",
        T::DropCluster => "SET WITHOUT CLUSTER",
        T::ReplaceRelOptions => "SET",
        T::AddOf => "OF",
        T::DropOf => "NOT OF",
        T::SetLogged => "SET LOGGED",
        T::SetUnLogged => "SET UNLOGGED",
        T::SetAccessMethod => "SET ACCESS METHOD",
        T::SetTableSpace => "SET TABLESPACE",
        T::AddInherit => "INHERIT",
        T::DropInherit => "NO INHERIT",
        T::AttachPartition => "ATTACH PARTITION",
        T::DetachPartition => "DETACH PARTITION",
        T::DetachPartitionFinalize => "DETACH PARTITION ... FINALIZE",
        T::EnableTrig => "ENABLE TRIGGER",
        T::EnableAlwaysTrig => "ENABLE ALWAYS TRIGGER",
        T::EnableReplicaTrig => "ENABLE REPLICA TRIGGER",
        T::DisableTrig => "DISABLE TRIGGER",
        T::EnableTrigAll => "ENABLE TRIGGER ALL",
        T::DisableTrigAll => "DISABLE TRIGGER ALL",
        T::EnableTrigUser => "ENABLE TRIGGER USER",
        T::DisableTrigUser => "DISABLE TRIGGER USER",
        T::EnableRule => "ENABLE RULE",
        T::EnableAlwaysRule => "ENABLE ALWAYS RULE",
        T::EnableReplicaRule => "ENABLE REPLICA RULE",
        T::DisableRule => "DISABLE RULE",
        T::EnableRowSecurity => "ENABLE ROW SECURITY",
        T::DisableRowSecurity => "DISABLE ROW SECURITY",
        T::ForceRowSecurity => "FORCE ROW SECURITY",
        T::NoForceRowSecurity => "NO FORCE ROW SECURITY",
        _ => "ALTER TABLE",
    }
}

/// `get_rolespec_oid`.
pub(crate) fn role_oid(cat: &CatalogSnapshot, ctx: &QueryCtx, r: &ast::RoleSpec) -> Result<Oid> {
    use ast::RoleSpecType as R;
    let name = match r.roletype {
        R::CString => r.rolename.clone().unwrap_or_default(),
        R::CurrentUser | R::CurrentRole => return Ok(ctx.role),
        R::SessionUser => ctx.guc.guc().str("session_authorization").to_string(),
        R::Public => "public".into(),
    };
    match cat.authid_by_name(&name) {
        Some(a) if r.roletype != R::Public => Ok(a.oid),
        _ => Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "role \"%s\" does not exist", name
        )),
    }
}

pub(crate) fn alter_table(
    cx: &Cx,
    stmt: &ast::AlterTableStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let restarts = ctx.session.xact_restarts.get();
    let r = alter_table_rec(cx, stmt, ctx, notices, false, false)?;
    // DETACH CONCURRENTLY committed its catalogs itself
    Ok(r.filter(|_| ctx.session.xact_restarts.get() == restarts))
}

/// `cmd` on inheritance child `child` of the table being altered
/// (ATExecAddColumn's and ATExecDropColumn's recursion): the catalogs
/// after it. It goes on to the child's own children.
fn recurse_child(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    child: Oid,
    cmd: ast::AlterTableCmd,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    recurse_child_as(cx, ctx, cat, child, cmd, notices, (true, false))
}

/// [`recurse_child`]; `inh`: the child goes on to its own children;
/// `typed`: `child` is a typed table of the composite type being altered.
fn recurse_child_as(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    child: Oid,
    cmd: ast::AlterTableCmd,
    notices: &mut Vec<PgError>,
    (inh, typed): (bool, bool),
) -> Result<CatalogSnapshot> {
    let r = cat.rel(child).unwrap();
    let stmt = ast::AlterTableStmt {
        relation: ast::RangeVar {
            catalogname: None,
            schemaname: cat.namespace(r.relnamespace).map(|n| n.nspname.clone()),
            relname: r.relname.clone(),
            inh,
            relpersistence: r.relpersistence,
            alias: None,
            location: -1,
        },
        cmds: vec![cmd],
        objtype: ObjectType::Table,
        missing_ok: false,
    };
    let ccx = Cx {
        cat,
        sp: cx.sp,
        sql: cx.sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
        dt: cx.dt,
    };
    Ok(alter_table_rec(&ccx, &stmt, ctx, notices, !typed, typed)?.unwrap_or_else(|| copy(cat)))
}

/// The strongest lock ALTER TABLE's subcommands need (stock's lock
/// levels; each subcommand below AccessExclusiveLock only touches
/// catalog rows readers see per statement, or scans without rewriting).
// matches src/backend/commands/tablecmds.c AlterTableGetLockLevel
fn alter_table_lock_level(cmds: &[ast::AlterTableCmd]) -> i32 {
    use storage::lmgr::{ACCESS_EXCLUSIVE, SHARE_ROW_EXCLUSIVE, SHARE_UPDATE_EXCLUSIVE};
    let level = |cmd: &ast::AlterTableCmd| match cmd.subtype {
        T::EnableTrig
        | T::EnableAlwaysTrig
        | T::EnableReplicaTrig
        | T::EnableTrigAll
        | T::EnableTrigUser
        | T::DisableTrig
        | T::DisableTrigAll
        | T::DisableTrigUser => SHARE_ROW_EXCLUSIVE,
        T::AddConstraint | T::ReAddConstraint => match &cmd.def {
            Some(Node::Constraint(c)) if c.contype == ConstrType::Foreign => SHARE_ROW_EXCLUSIVE,
            _ => ACCESS_EXCLUSIVE,
        },
        T::SetStatistics
        | T::ClusterOn
        | T::DropCluster
        | T::SetOptions
        | T::ResetOptions
        | T::ValidateConstraint => SHARE_UPDATE_EXCLUSIVE,
        // AlterTableGetRelOptionsLockLevel (reloptions.c relOpts lockmode)
        T::SetRelOptions | T::ResetRelOptions => match &cmd.def {
            Some(Node::List(l)) if !l.is_empty() => {
                let ax = l.iter().any(|n| {
                    matches!(n, Node::DefElem(d) if matches!(
                        d.defname.as_str(),
                        "autosummarize"
                            | "user_catalog_table"
                            | "fastupdate"
                            | "security_barrier"
                            | "security_invoker"
                            | "pages_per_range"
                            | "gin_pending_list_limit"
                            | "buffering"
                            | "check_option"
                    ))
                });
                if ax {
                    ACCESS_EXCLUSIVE
                } else {
                    SHARE_UPDATE_EXCLUSIVE
                }
            }
            _ => ACCESS_EXCLUSIVE,
        },
        // (an INSERT through the parent may route with its old partition
        // descriptor: partition::Router locks the leaf and rechecks the
        // default partition)
        T::AttachPartition | T::DetachPartitionFinalize => SHARE_UPDATE_EXCLUSIVE,
        T::DetachPartition => match &cmd.def {
            Some(Node::PartitionCmd(pc)) if pc.concurrent => SHARE_UPDATE_EXCLUSIVE,
            _ => ACCESS_EXCLUSIVE,
        },
        _ => ACCESS_EXCLUSIVE,
    };
    cmds.iter()
        .map(level)
        .fold(SHARE_UPDATE_EXCLUSIVE, i32::max)
}

/// [`alter_table`]; `recursing`: on an inheritance child, for its parent;
/// `typed`: on a typed table, for its composite type (ATPrepCmd's
/// `recursing`, but not ATExecAddColumn's).
fn alter_table_rec(
    cx: &Cx,
    stmt: &ast::AlterTableStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    recursing: bool,
    typed: bool,
) -> Result<Option<CatalogSnapshot>> {
    let prep_recursing = recursing || typed;
    let Some(relid) = alter_target_of(cx, ctx, &stmt.relation, stmt.missing_ok, stmt.objtype)?
    else {
        skip_notice(notices, &stmt.relation.relname);
        return Ok(None);
    };
    crate::lockcmds::lock_rel(ctx, relid, alter_table_lock_level(&stmt.cmds))?;
    let cat = cx.cat;
    let rel = cat.rel(relid).unwrap().clone();
    if stmt.objtype == ObjectType::ForeignTable && rel.relkind != b'f' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a foreign table", &rel.relname
        ));
    }
    if stmt.objtype == ObjectType::Index && !matches!(rel.relkind, b'i' | b'I') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not an index", &rel.relname
        ));
    }
    if others_temp(cat, ctx, relid) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter temporary tables of other sessions"
        ));
    }
    crate::trigger::check_not_in_use(ctx, relid, "ALTER TABLE")?;
    // Phase 1 (ATPrepCmd): checks and transforms, then each into its pass.
    let mut passes: Vec<Vec<Work>> = (0..12).map(|_| Vec::new()).collect();
    const DROP: usize = 0;
    const ALTER_TYPE: usize = 1;
    const ADD_COL: usize = 2;
    const OLD_INDEX: usize = 4;
    const OLD_CONSTR: usize = 5;
    const PK_NOT_NULL: usize = 6;
    const COL_ATTRS: usize = 7;
    const ADD_INDEX: usize = 8;
    const ADD_CONSTR: usize = 9;
    const ADD_OTHERCONSTR: usize = 10;
    const MISC: usize = 11;
    let mut ps = ParseState::new(cx);
    let mut chg_persistence = false;
    let mut chg_am = false;
    let mut new_tablespace: Option<Oid> = None;
    // ATTypedTableRecursion: what ALTER TYPE does to the typed tables
    let mut typed: Vec<(Oid, ast::AlterTableCmd)> = Vec::new();
    for cmd in &stmt.cmds {
        // matches tablecmds.c ATPrepCmd: only FINALIZE on a partition
        // pending detach
        if rel.relispartition
            && cmd.subtype != T::DetachPartitionFinalize
            && cat.pending_detach(relid).is_some()
        {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot alter partition \"%s\" with an incomplete detach", &rel.relname
            )
            .hint(
                "Use ALTER TABLE ... DETACH PARTITION ... FINALIZE to complete the pending detach operation.",
                vec![],
            ));
        }
        let part_cmd = matches!(
            cmd.subtype,
            T::AttachPartition | T::DetachPartition | T::DetachPartitionFinalize
        );
        // transformPartitionCmd: the parent has to be partitioned (this runs
        // before ATSimplePermissions).
        if rel.relkind == b'I'
            && matches!(&cmd.def, Some(Node::PartitionCmd(pc)) if pc.bound.is_some())
        {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "\"%s\" is not a partitioned table", &rel.relname
            ));
        }
        // ATSimplePermissions: what partitioned tables take.
        let partitioned_ok = rel.relkind == b'p'
            && (part_cmd
                || matches!(
                    cmd.subtype,
                    T::AddColumn
                        | T::ColumnDefault
                        | T::SetNotNull
                        | T::DropNotNull
                        | T::AlterColumnType
                        | T::SetExpression
                        | T::DropExpression
                        | T::DropColumn
                        | T::DropConstraint
                        | T::ValidateConstraint
                        | T::SetOptions
                        | T::ResetOptions
                        | T::EnableTrig
                        | T::EnableAlwaysTrig
                        | T::EnableReplicaTrig
                        | T::DisableTrig
                        | T::EnableTrigAll
                        | T::DisableTrigAll
                        | T::EnableTrigUser
                        | T::DisableTrigUser
                        | T::EnableRule
                        | T::EnableAlwaysRule
                        | T::EnableReplicaRule
                        | T::DisableRule
                )
                || matches!(
                    cmd.subtype,
                    T::AddConstraint | T::AddIdentity | T::SetIdentity | T::DropIdentity
                ));
        let kinds = altertable::relkinds(cmd.subtype);
        // ATSimplePermissions: what views take.
        let view_ok = rel.relkind == b'v' && matches!(cmd.subtype, T::ColumnDefault);
        // ATSimplePermissions: what foreign tables take.
        let foreign_ok = rel.relkind == b'f'
            && matches!(
                cmd.subtype,
                T::AddColumn
                    | T::ColumnDefault
                    | T::DropNotNull
                    | T::SetNotNull
                    | T::SetExpression
                    | T::DropExpression
                    | T::DropColumn
                    | T::AddConstraint
                    | T::DropConstraint
                    | T::AlterColumnType
                    | T::AddInherit
                    | T::DropInherit
                    | T::ValidateConstraint
                    | T::EnableTrig
                    | T::EnableAlwaysTrig
                    | T::EnableReplicaTrig
                    | T::DisableTrig
                    | T::EnableTrigAll
                    | T::DisableTrigAll
                    | T::EnableTrigUser
                    | T::DisableTrigUser
                    | T::GenericOptions
                    | T::AlterColumnGenericOptions
                    | T::SetOptions
                    | T::ResetOptions
            );
        // ATSimplePermissions: what composite types take.
        let composite_ok = rel.relkind == b'c'
            && matches!(
                cmd.subtype,
                T::AddColumn | T::DropColumn | T::AlterColumnType
            );
        let foreign_only = matches!(
            cmd.subtype,
            T::GenericOptions | T::AlterColumnGenericOptions
        );
        if (part_cmd
            && rel.relkind != b'p'
            && !(cmd.subtype == T::AttachPartition && rel.relkind == b'I'))
            || (foreign_only && rel.relkind != b'f')
            || match kinds {
                Some(k) => !k.contains(&rel.relkind),
                None => {
                    rel.relkind != b'r'
                        && !partitioned_ok
                        && !view_ok
                        && !foreign_ok
                        && !composite_ok
                        && cmd.subtype != T::ChangeOwner
                }
            }
        {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "ALTER action %s cannot be performed on relation \"%s\"",
                cmd_name(cmd.subtype),
                &rel.relname
            )
            .detail(relkind_detail(rel.relkind), vec![]));
        }
        let col = cmd.name.as_deref().unwrap_or_default();
        // ATPrepAlterColumnType: the type of an inherited column changes in
        // the children too.
        if cmd.subtype == T::AlterColumnType
            && !stmt.relation.inh
            && !prep_recursing
            && !cat.inheritance_children(relid).is_empty()
        {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "type of inherited column \"%s\" must be changed in child tables too", col
            ));
        }
        if rel.relkind == b'c' && matches!(cmd.subtype, T::AddColumn | T::DropColumn) {
            for t in typed_tables(cat, relid, cmd.behavior)? {
                typed.push((t, cmd.clone()));
            }
        }
        let (pass, w) = match cmd.subtype {
            T::AddColumn => {
                let Some(Node::ColumnDef(def)) = &cmd.def else {
                    return Err(not_supported("this ADD COLUMN"));
                };
                if rel.reloftype != 0 && !prep_recursing {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "cannot add column to typed table"
                    ));
                }
                if rel.relispartition && !prep_recursing {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "cannot add column to a partition"
                    ));
                }
                (
                    ADD_COL,
                    Work::AddColumn {
                        def,
                        if_not_exists: cmd.missing_ok,
                    },
                )
            }
            T::ColumnDefault => (
                if cmd.def.is_some() {
                    ADD_OTHERCONSTR
                } else {
                    DROP
                },
                Work::Default {
                    col,
                    raw: cmd.def.as_ref(),
                },
            ),
            T::SetOptions | T::ResetOptions => (
                MISC,
                Work::AttOptions(col, def_elems(&cmd.def), cmd.subtype == T::ResetOptions),
            ),
            T::GenericOptions => (MISC, Work::FdwOptions(def_elems(&cmd.def))),
            T::AlterColumnGenericOptions => {
                (MISC, Work::ColumnFdwOptions(col, def_elems(&cmd.def)))
            }
            T::DropNotNull => (DROP, Work::DropNotNull(col)),
            T::SetExpression => {
                let Some(raw) = cmd.def.as_ref() else {
                    return Err(not_supported("this SET EXPRESSION"));
                };
                (3, Work::SetExpression { col, raw })
            }
            T::DropExpression => {
                // ATPrepDropExpression
                if !stmt.relation.inh
                    && !prep_recursing
                    && !cat.inheritance_children(relid).is_empty()
                {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "ALTER TABLE / DROP EXPRESSION must be applied to child tables too"
                    ));
                }
                if !prep_recursing {
                    let Some(a) = cat.attribute_by_name(relid, col) else {
                        return Err(error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column \"%s\" of relation \"%s\" does not exist", col, &rel.relname
                        ));
                    };
                    if a.attinhcount > 0 {
                        return Err(error!(
                            sqlstate::INVALID_TABLE_DEFINITION,
                            "cannot drop generation expression from inherited column"
                        ));
                    }
                }
                (
                    DROP,
                    Work::DropExpression {
                        col,
                        missing_ok: cmd.missing_ok,
                    },
                )
            }
            T::SetNotNull => (
                COL_ATTRS,
                Work::AddNotNull {
                    col: col.to_string(),
                    // a recursing ATExecSetNotNull names the constraint
                    name: match &cmd.def {
                        Some(Node::Constraint(c)) => c.conname.clone(),
                        _ => None,
                    },
                    propagate: true,
                    set: true,
                    pk: false,
                    not_valid: false,
                },
            ),
            T::AddConstraint => match &cmd.def {
                Some(Node::Constraint(c))
                    if rel.relkind == b'f'
                        && matches!(
                            c.contype,
                            ConstrType::Primary
                                | ConstrType::Unique
                                | ConstrType::Exclusion
                                | ConstrType::Foreign
                        ) =>
                {
                    let what = match c.contype {
                        ConstrType::Primary => "primary key",
                        ConstrType::Unique => "unique",
                        ConstrType::Exclusion => "exclusion",
                        _ => "foreign key",
                    };
                    return Err(cx.pos(
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "%s constraints are not supported on foreign tables", what
                        ),
                        c.location,
                    ));
                }
                Some(Node::Constraint(c)) if c.contype == ConstrType::NotNull => (
                    COL_ATTRS,
                    Work::AddNotNull {
                        col: c.keys.first().cloned().unwrap_or_default(),
                        name: c.conname.clone(),
                        propagate: !c.is_no_inherit,
                        set: false,
                        pk: false,
                        not_valid: c.skip_validation,
                    },
                ),
                Some(Node::Constraint(c)) => match c.contype {
                    ConstrType::Check => (ADD_CONSTR, Work::AddCheck((**c).clone())),
                    ConstrType::Unique | ConstrType::Primary => {
                        let primary = c.contype == ConstrType::Primary;
                        let rv = ast::RangeVar {
                            inh: stmt.relation.inh,
                            ..crate::constraints::rangevar_of(cat, relid)
                        };
                        if rel.relkind == b'p'
                            && let Some(e) =
                                crate::indexcmds::unique_foreign_partition_error(cat, relid, true)
                        {
                            return Err(e);
                        }
                        if let Some(ixname) = &c.indexname {
                            let ix = crate::constraints::check_using_index(cx, c, relid, ixname)?;
                            // ATExecAddIndexConstraint
                            if rel.relkind == b'p' {
                                return Err(error!(
                                    sqlstate::FEATURE_NOT_SUPPORTED,
                                    "ALTER TABLE / ADD CONSTRAINT USING INDEX is not supported on partitioned tables"
                                ));
                            }
                            if primary {
                                let ind = cat.index(ix).unwrap();
                                for &k in &ind.indkey[..ind.indnkeyatts as usize] {
                                    let col = cat.attribute(relid, k).unwrap().attname.clone();
                                    passes[COL_ATTRS].push(Work::AddNotNull {
                                        col,
                                        name: None,
                                        propagate: true,
                                        set: false,
                                        pk: false,
                                        not_valid: false,
                                    });
                                }
                            }
                            (ADD_INDEX, Work::UsingIndex((**c).clone(), ix))
                        } else {
                            let inh = stmt.relation.inh;
                            let stmt = crate::constraints::index_stmt(cx, c, &rv, None)?;
                            // ATPrepAddPrimaryKey runs after the drops and
                            // explicit constraints (before COL_ATTRS)
                            if primary {
                                for col in &c.keys {
                                    passes[PK_NOT_NULL].push(Work::PkNotNull {
                                        col: col.clone(),
                                        inh,
                                    });
                                }
                            }
                            (ADD_INDEX, Work::AddIndex(stmt))
                        }
                    }
                    ConstrType::Foreign => (ADD_OTHERCONSTR, Work::AddForeignKey((**c).clone())),
                    ConstrType::Exclusion => (
                        ADD_INDEX,
                        Work::AddIndex(crate::constraints::index_stmt(
                            cx,
                            c,
                            &ast::RangeVar {
                                inh: stmt.relation.inh,
                                ..crate::constraints::rangevar_of(cat, relid)
                            },
                            None,
                        )?),
                    ),
                    _ => return Err(not_supported("this ADD CONSTRAINT")),
                },
                _ => return Err(not_supported("this ADD CONSTRAINT")),
            },
            T::DropConstraint => (
                DROP,
                Work::DropConstraint {
                    name: col,
                    missing_ok: cmd.missing_ok,
                    cascade: cmd.behavior == ast::DropBehavior::Cascade,
                },
            ),
            T::ValidateConstraint => (MISC, Work::ValidateConstraint(col)),
            T::DropColumn if rel.reloftype != 0 && !prep_recursing => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot drop column from typed table"
                ));
            }
            T::DropColumn => (
                DROP,
                Work::DropColumn {
                    col,
                    missing_ok: cmd.missing_ok,
                    cascade: cmd.behavior == ast::DropBehavior::Cascade,
                },
            ),
            T::AlterColumnType => {
                let Some(Node::ColumnDef(def)) = &cmd.def else {
                    return Err(not_supported("this ALTER COLUMN TYPE"));
                };
                if rel.reloftype != 0 && !prep_recursing {
                    let e = error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "cannot alter column type of typed table"
                    );
                    return Err(ps.pos(e, def.location));
                }
                let (attnum, t, transform) = prep_alter_type(&mut ps, relid, col, def)?;
                // the USING expression is mapped to each child's columns
                // (map_variable_attnos): a whole-row reference can't be
                if def.raw_default.is_some()
                    && stmt.relation.inh
                    && !cat.inheritance_children(relid).is_empty()
                {
                    let mut whole = false;
                    crate::nodes::walk_expr(&transform, 0, &mut |e, d| {
                        whole |= match e {
                            Expr::Var(v) => d == 0 && v.varattno == 0,
                            Expr::Row(r) => {
                                r.row_typeid == rel.reltype
                                    && r.row_format == ast::CoercionForm::ImplicitCast
                            }
                            _ => false,
                        };
                        true
                    });
                    if whole {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "cannot convert whole-row table reference"
                        )
                        .detail(
                            "USING expression contains a whole-row table reference.",
                            vec![],
                        ));
                    }
                }
                if rel.relkind == b'c' {
                    crate::typealter::find_composite_type_dependencies(
                        cx,
                        ctx,
                        rel.reltype,
                        relid,
                    )?;
                    for t in typed_tables(cat, relid, cmd.behavior)? {
                        typed.push((t, cmd.clone()));
                    }
                }
                // relations without storage check now, others in phase 3
                if matches!(rel.relkind, b'f' | b'p') {
                    crate::typealter::find_composite_type_dependencies(
                        cx,
                        ctx,
                        rel.reltype,
                        relid,
                    )?;
                }
                if !prep_recursing
                    && cat
                        .attribute(relid, attnum)
                        .is_some_and(|a| a.attinhcount > 0)
                {
                    let e = error!(
                        sqlstate::INVALID_TABLE_DEFINITION,
                        "cannot alter inherited column \"%s\"", col
                    );
                    return Err(ps.pos(e, def.location));
                }
                if crate::partition::key_uses(cat, relid, attnum)? {
                    let e = error!(
                        sqlstate::INVALID_TABLE_DEFINITION,
                        "cannot alter column \"%s\" because it is part of the partition key of relation \"%s\"",
                        col,
                        &rel.relname
                    );
                    return Err(ps.pos(e, def.location));
                }
                // matches src/backend/commands/tablecmds.c ATPrepAlterColumnType
                crate::aclchk::check_type_usage(ctx, cat, t.typid)?;
                (
                    ALTER_TYPE,
                    Work::AlterType {
                        col,
                        def,
                        attnum,
                        t,
                        transform,
                    },
                )
            }
            T::ChangeOwner => {
                let r = cmd.newowner.as_ref().unwrap();
                (MISC, Work::Owner(role_oid(cat, ctx, r)?))
            }
            T::SetRelOptions | T::ResetRelOptions => {
                let defs: Vec<ast::DefElem> = match &cmd.def {
                    Some(Node::List(l)) => (l.iter())
                        .filter_map(|n| match n {
                            Node::DefElem(d) => Some((**d).clone()),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                (
                    MISC,
                    Work::Options {
                        defs,
                        reset: cmd.subtype == T::ResetRelOptions,
                    },
                )
            }
            T::AlterConstraint => match &cmd.def {
                Some(Node::ATAlterConstraint(c)) => (MISC, Work::AlterConstraint(c)),
                _ => return Err(not_supported("this ALTER CONSTRAINT")),
            },
            T::ReplicaIdentity => match &cmd.def {
                Some(Node::ReplicaIdentityStmt(r)) => (MISC, Work::ReplicaIdentity(r)),
                _ => return Err(not_supported("this REPLICA IDENTITY")),
            },
            T::SetStatistics => {
                let target = match &cmd.def {
                    Some(Node::Integer(i)) => Some(*i as i64),
                    _ => None,
                };
                (
                    MISC,
                    Work::ColumnOption(altertable::ColOpt::Statistics {
                        col: cmd.name.as_deref(),
                        num: cmd.num,
                        target,
                    }),
                )
            }
            T::SetStorage | T::SetCompression => {
                let Some(Node::String(s)) = &cmd.def else {
                    return Err(not_supported("this ALTER COLUMN option"));
                };
                (
                    MISC,
                    Work::ColumnOption(if cmd.subtype == T::SetStorage {
                        altertable::ColOpt::Storage(col, s)
                    } else {
                        altertable::ColOpt::Compression(col, s)
                    }),
                )
            }
            T::AddOf => match &cmd.def {
                Some(Node::TypeName(t)) => (MISC, Work::AddOf(t)),
                _ => return Err(not_supported("this OF type")),
            },
            T::DropOf => (MISC, Work::DropOf),
            T::SetLogged | T::SetUnLogged => {
                let logged = cmd.subtype == T::SetLogged;
                if chg_persistence {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot change persistence setting twice"
                    ));
                }
                match altertable::prep_persistence(cat, &rel, relid, logged)? {
                    None => (MISC, Work::Nothing),
                    Some(p) => {
                        chg_persistence = true;
                        (MISC, Work::SetPersistence(p))
                    }
                }
            }
            T::SetAccessMethod => {
                if chg_am {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot have multiple SET ACCESS METHOD subcommands"
                    ));
                }
                let am = altertable::prep_access_method(ctx, cat, &rel, cmd.name.as_deref())?;
                if rel.relam == am {
                    (MISC, Work::Nothing)
                } else {
                    chg_am = true;
                    (MISC, Work::SetAccessMethod(am))
                }
            }
            T::SetTableSpace => {
                let spc = altertable::prep_tablespace(cx, ctx, col)?;
                if new_tablespace.is_some() {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "cannot have multiple SET TABLESPACE subcommands"
                    ));
                }
                new_tablespace = Some(spc);
                (MISC, Work::Nothing)
            }
            // SET WITHOUT OIDS: a no-op now (ATPrepCmd AT_DropOids)
            T::DropOids => (MISC, Work::Nothing),
            T::ClusterOn => (MISC, Work::ClusterOn(Some(col))),
            T::DropCluster => (MISC, Work::ClusterOn(None)),
            T::AddInherit | T::DropInherit => match &cmd.def {
                Some(Node::RangeVar(rv)) => (MISC, Work::Inherit(rv, cmd.subtype == T::AddInherit)),
                _ => return Err(not_supported("this ALTER TABLE subcommand")),
            },
            T::AttachPartition | T::DetachPartition | T::DetachPartitionFinalize => {
                match &cmd.def {
                    Some(Node::PartitionCmd(pc)) => (MISC, Work::Partition(pc, cmd.subtype)),
                    _ => return Err(not_supported("this ALTER TABLE subcommand")),
                }
            }
            T::EnableTrig
            | T::EnableAlwaysTrig
            | T::EnableReplicaTrig
            | T::DisableTrig
            | T::EnableTrigAll
            | T::DisableTrigAll
            | T::EnableTrigUser
            | T::DisableTrigUser => {
                let (fires, all, skip_system) = match cmd.subtype {
                    T::EnableTrig => (b'O', false, false),
                    T::EnableAlwaysTrig => (b'A', false, false),
                    T::EnableReplicaTrig => (b'R', false, false),
                    T::DisableTrig => (b'D', false, false),
                    T::EnableTrigAll => (b'O', true, false),
                    T::DisableTrigAll => (b'D', true, false),
                    T::EnableTrigUser => (b'O', true, true),
                    _ => (b'D', true, true),
                };
                (
                    MISC,
                    Work::Trigger {
                        name: (!all).then_some(col),
                        fires,
                        skip_system,
                    },
                )
            }
            T::EnableRule | T::EnableAlwaysRule | T::EnableReplicaRule | T::DisableRule => {
                let fires = match cmd.subtype {
                    T::EnableRule => b'O',
                    T::EnableAlwaysRule => b'A',
                    T::EnableReplicaRule => b'R',
                    _ => b'D',
                };
                (MISC, Work::Rule { name: col, fires })
            }
            T::EnableRowSecurity
            | T::DisableRowSecurity
            | T::ForceRowSecurity
            | T::NoForceRowSecurity => (
                MISC,
                Work::RowSecurity {
                    force: matches!(cmd.subtype, T::ForceRowSecurity | T::NoForceRowSecurity),
                    on: matches!(cmd.subtype, T::EnableRowSecurity | T::ForceRowSecurity),
                },
            ),
            _ => return Err(not_supported("this ALTER TABLE subcommand")),
        };
        passes[pass].push(w);
    }
    let _ = OLD_CONSTR;
    let mut tab = Altered {
        relid,
        relname: rel.relname.clone(),
        old: cat,
        cur: copy(cat),
        rewrite: false,
        rewrite_reason: 0,
        verify_not_null: false,
        newvals: Vec::new(),
        recurse: stmt.relation.inh,
        recursing,
        verify: Vec::new(),
        verify_fks: Vec::new(),
        gen_attnums: Vec::new(),
        lockmode: alter_table_lock_level(&stmt.cmds),
        new_tablespace,
        stats_rebuild: Vec::new(),
        rebuild: Default::default(),
    };
    // Phase 2 (ATRewriteCatalogs).
    for pass in 0..passes.len() {
        let work = std::mem::take(&mut passes[pass]);
        let mut readd = Vec::new();
        for w in work {
            exec_cmd(cx, ctx, &mut tab, w, notices, &mut passes, &mut readd)?;
            ctx.xact.command_counter_increment()?;
        }
        if pass == ALTER_TYPE {
            // ATPostAlterTypeCleanup: the indexes and constraints using
            // changed columns are dropped and made again.
            let (ixs, cons) = rebuild::cleanup(cx, ctx, &mut tab)?;
            passes[OLD_INDEX].extend(ixs.into_iter().map(Work::ReAdd));
            passes[OLD_CONSTR].extend(cons.into_iter().map(Work::ReAdd));
            // NOT NULL constraints of changed columns are dropped now and
            // made again by name, ahead of the others.
            for (attnum, name) in readd {
                // (the constraint comment survives, like the other rebuilt constraints)
                let comment = match tab.cur.not_null_constraint(relid, attnum) {
                    Some(c) => tab.cur.get_comment(ctx.xact, 2606, c.oid, 0)?,
                    None => None,
                };
                tab.cur = tab.cur.drop_not_null(ctx.xact, relid, attnum, true)?;
                ctx.xact.command_counter_increment()?;
                passes[OLD_CONSTR].insert(
                    0,
                    Work::ReAddNotNull {
                        attnum,
                        name,
                        comment,
                    },
                );
            }
            // the statistics objects are dropped now and made again
            if !tab.stats_rebuild.is_empty() {
                let cur = copy(&tab.cur);
                let ccx = Cx {
                    cat: &cur,
                    sp: cx.sp,
                    sql: cx.sql,
                    dt: cx.dt,
                    params: cx.params,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                tab.cur =
                    crate::statscmds::drop_for_rebuild(&ccx, ctx, &tab.stats_rebuild, notices)?;
                ctx.xact.command_counter_increment()?;
                for r in tab.stats_rebuild.drain(..) {
                    passes[MISC].push(Work::ReAddStatistics(r));
                }
            }
        }
    }
    for (child, cmd) in typed {
        tab.cur = recurse_child_as(cx, ctx, &tab.cur, child, cmd, notices, (true, true))?;
        ctx.xact.command_counter_increment()?;
    }
    // Check to see if a toast table must be added.
    if rel.relkind == b'r'
        && let Some(s) = tab.cur.ensure_toast(ctx.xact, relid)?
    {
        tab.cur = s;
        ctx.xact.command_counter_increment()?;
    }
    // Phase 3 (ATRewriteTables).
    phase3(cx, ctx, &mut tab)?;
    Ok(Some(tab.cur))
}

/// `ATPrepAlterColumnType`: the column, its new type, and the expression
/// computing the new value from the old row.
fn prep_alter_type(
    ps: &mut ParseState,
    relid: Oid,
    col: &str,
    def: &ast::ColumnDef,
) -> Result<(i16, ColumnType, Expr)> {
    let cx = ps.cx;
    let cat = cx.cat;
    let relname = cat.rel(relid).unwrap().relname.clone();
    // transformAlterTableStmt: the USING expression over the table's row,
    // then the column (no position).
    let given = def.raw_default.is_some();
    let using = match &def.raw_default {
        Some(raw) => {
            let mut p = ParseState::new(cx);
            let rv = ast::RangeVar {
                catalogname: None,
                schemaname: (cat.namespace(cat.rel(relid).unwrap().relnamespace))
                    .map(|n| n.nspname.clone()),
                relname: relname.clone(),
                inh: true,
                relpersistence: b'p',
                alias: None,
                location: -1,
            };
            let ns = p.add_relation(&rv)?;
            p.namespace.push(ns);
            Some(p.with_kind(ExprKind::AlterColTransform, |p| p.transform_expr(raw))?)
        }
        None => None,
    };
    let att = (cat.attributes(relid).iter())
        .find(|a| a.attname == col && !a.attisdropped)
        .ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", col, &relname
            )
        })?
        .clone();
    // ATPrepAlterColumnType
    if att.attnum <= 0 {
        return Err(ps.pos(
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot alter system column \"%s\"", col
            ),
            def.location,
        ));
    }
    if att.attgenerated != 0 && given {
        return Err(ps.pos(
            error!(
                sqlstate::INVALID_COLUMN_DEFINITION,
                "cannot specify USING when altering type of generated column"
            )
            .detail(
                "Column \"%s\" is a generated column.",
                errors::args![col.to_string()],
            ),
            def.location,
        ));
    }
    let (typid, typmod) = ps.typename_type_id_and_mod(&def.type_name)?;
    if att.attgenerated == b'v' {
        crate::generated::check_virtual_type(cat, col, typid)?;
    }
    let collation = crate::utility::get_column_def_collation(cx, def, None, typid, true)?;
    let t = cat.typ(typid).unwrap();
    if t.typtype == b'p' {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "column \"%s\" has pseudo-type %s",
            col,
            cx.format_type(typid)
        ));
    }
    if let Some(r) = cat.rel(relid) {
        cat.check_not_member_of_itself(r.reltype, typid)?;
    }
    let ndims = def.type_name.array_bounds.len() as i16;
    // Only tables have rows to transform.
    if !matches!(cat.rel(relid).map(|r| r.relkind), Some(b'r' | b'p')) {
        if given {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a table", &relname
            ));
        }
        let t = ColumnType {
            typid,
            typmod,
            collation,
            ndims,
        };
        return Ok((att.attnum, t, column_var(cat, relid, att.attnum)));
    }
    let transform = using.unwrap_or_else(|| column_var(cat, relid, att.attnum));
    let from = transform.typ();
    let coerced = cx.coerce_to_target_type(
        transform,
        from,
        typid,
        typmod,
        CoercionContext::Assignment,
        CoercionForm::ImplicitCast,
        -1,
    )?;
    let Some(mut transform) = coerced else {
        let target = cx.format_type(typid);
        return Err(if given {
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "result of USING clause for column \"%s\" cannot be cast automatically to type %s",
                col,
                target
            )
            .hint("You might need to add an explicit cast.", vec![])
        } else {
            let q = guc::quote_identifier(col, false);
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "column \"%s\" cannot be cast automatically to type %s", col, target
            )
            .hint(
                "You might need to specify \"USING %s::%s\".",
                errors::args![
                    q,
                    crate::analyze::format_type_with_typemod(cx, typid, typmod)
                ],
            )
        });
    };
    try_assign_expr_collations(cx, &mut transform)?;
    Ok((
        att.attnum,
        ColumnType {
            typid,
            typmod,
            collation,
            ndims,
        },
        transform,
    ))
}

/// `ATExecCmd` for one work item.
fn exec_cmd<'a>(
    cx: &Cx,
    ctx: &QueryCtx,
    tab: &mut Altered<'a>,
    w: Work<'a>,
    notices: &mut Vec<PgError>,
    passes: &mut [Vec<Work<'a>>],
    readd: &mut Vec<(i16, String)>,
) -> Result<()> {
    let x = ctx.xact;
    let relid = tab.relid;
    let relname = tab.relname.clone();
    let no_column = |col: &str| {
        error!(
            sqlstate::UNDEFINED_COLUMN,
            "column \"%s\" of relation \"%s\" does not exist", col, &relname
        )
    };
    // The live column `col`, or the error.
    let find = |cat: &CatalogSnapshot, col: &str| -> Result<i16> {
        let a = (cat.attributes(relid).iter())
            .find(|a| a.attname == col && !a.attisdropped)
            .ok_or_else(|| no_column(col))?;
        if a.attnum <= 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot alter system column \"%s\"", col
            ));
        }
        Ok(a.attnum)
    };
    match w {
        Work::AddColumn { def, if_not_exists } => {
            // A child that has the column already: one more parent.
            if tab.recursing
                && let Some(a) = (tab.cur.attribute_by_name(relid, &def.colname))
                    .filter(|a| a.attnum > 0)
                    .cloned()
            {
                let pcx = Cx {
                    cat: &tab.cur,
                    sp: cx.sp,
                    sql: cx.sql,
                    params: None,
                    warnings: Default::default(),
                    opened: Default::default(),
                    dt: cx.dt,
                };
                let (c, _) =
                    crate::utility::column_def(&mut ParseState::new(&pcx), def, &relname, true)?;
                if c.typid != a.atttypid || c.typmod != a.atttypmod {
                    return Err(error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "child table \"%s\" has different type for column \"%s\"",
                        &relname,
                        &def.colname
                    ));
                }
                tab.cur = (tab.cur).set_column_inheritance(
                    x,
                    relid,
                    a.attnum,
                    a.attinhcount + 1,
                    a.attislocal,
                )?;
                notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "merging definition of column \"%s\" for child \"%s\"",
                    &def.colname,
                    &relname
                ));
                return Ok(());
            }
            // check_for_column_name_collision
            if let Some(a) = tab.cur.attribute_by_name(relid, &def.colname) {
                if a.attnum <= 0 {
                    return Err(error!(
                        sqlstate::DUPLICATE_COLUMN,
                        "column name \"%s\" conflicts with a system column name", &def.colname
                    ));
                }
                if if_not_exists {
                    notices.push(report!(
                        Notice,
                        sqlstate::DUPLICATE_COLUMN,
                        "column \"%s\" of relation \"%s\" already exists, skipping",
                        &def.colname,
                        &relname
                    ));
                    return Ok(());
                }
                return Err(error!(
                    sqlstate::DUPLICATE_COLUMN,
                    "column \"%s\" of relation \"%s\" already exists", &def.colname, &relname
                ));
            }
            let pcx = Cx {
                cat: &tab.cur,
                sp: cx.sp,
                dt: cx.dt,
                sql: cx.sql,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            let mut ps = ParseState::new(&pcx);
            let col = crate::utility::column_def(&mut ps, def, &relname, true)?;
            let default_expr = col.1;
            let mut col = col.0;
            // BuildDescForRelation
            crate::aclchk::check_type_usage(ctx, &tab.cur, col.typid)?;
            // a domain's default is what the existing rows get (not stored
            // as the column's default)
            let type_default = match (&default_expr, tab.cur.typ(col.typid)) {
                _ if col.generated != 0 => None,
                (None, Some(t)) if t.typdefaultbin.is_some() => {
                    let e =
                        crate::nodes::read::string_to_node(t.typdefaultbin.as_deref().unwrap())?;
                    let et = e.typ();
                    pcx.coerce_to_target_type(
                        e,
                        et,
                        col.typid,
                        col.typmod,
                        crate::analyze::CoercionContext::Assignment,
                        ast::CoercionForm::ImplicitCast,
                        -1,
                    )?
                }
                _ => None,
            };
            let eff_default = default_expr.clone().or(type_default);
            // a domain with constraints checks the NULL of the existing rows
            let domain_null = {
                let base = tab.cur.base_type(col.typid);
                let (nn, cks) = crate::exec::expr::domain_constraints(&tab.cur, col.typid)?;
                (col.generated == 0
                    && eff_default.is_none()
                    && base != col.typid
                    && (nn || !cks.is_empty()))
                .then(|| {
                    pcx.coerce_to_domain(
                        crate::analyze::null_const(base),
                        base,
                        -1,
                        col.typid,
                        crate::analyze::CoercionContext::Implicit,
                        ast::CoercionForm::ImplicitCast,
                        -1,
                        false,
                    )
                })
            };
            col.default_deps = match &default_expr {
                Some(e) => expr_references(&tab.cur, e)?,
                None => Vec::new(),
            };
            // AddRelationNewConstraints
            crate::aclchk::check_usage_on_types(ctx, &tab.cur, &col.default_deps)?;
            col.default = default_expr.as_ref().map(node_to_string);
            // The fast default: a non-volatile default evaluated once.
            let mut missing = None;
            if let Some(e) = &eff_default {
                // ExecInitFunc of the default when the table is scanned
                crate::aclchk::check_expr_funcs(&tab.cur, ctx.role, ctx.superuser, e)?;
                if is_volatile(&tab.cur, e) {
                    tab.rewrite = true;
                    tab.rewrite_reason |= 2;
                } else {
                    let r = run_plan(
                        &tab.cur,
                        ctx,
                        Plan::Result {
                            tlist: vec![e.clone()],
                            qual: Vec::new(),
                            child: None,
                        },
                    )?;
                    missing = r
                        .into_iter()
                        .next()
                        .and_then(|r| r.into_iter().next().flatten());
                }
            }
            // (a foreign table has no rows to give the default to)
            if tab.cur.rel(relid).is_some_and(|r| r.relkind == b'f') {
                missing = None;
            }
            let children = tab.cur.inheritance_children(relid);
            if !children.is_empty() && !tab.recurse {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "column must be added to child tables too"
                ));
            }
            if tab.recursing {
                (col.inhcount, col.is_local) = (1, false);
            }
            let not_null = col.not_null;
            let (attnum, next) = tab.cur.add_column(x, relid, &col, missing.clone())?;
            tab.cur = next;
            if !def.fdwoptions.is_empty() {
                x.command_counter_increment()?;
                tab.cur = crate::foreigncmds::alter_column_fdw_options(
                    &tab.cur,
                    ctx,
                    relid,
                    &def.colname,
                    &def.fdwoptions,
                )?;
            }
            if col.generated != 0
                && let Some(raw) = crate::generated::raw_expr(def)
            {
                // the expression is cooked once the column exists
                x.command_counter_increment()?;
                let gcx = Cx {
                    cat: &tab.cur,
                    sp: cx.sp,
                    dt: cx.dt,
                    sql: cx.sql,
                    params: None,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                let c = crate::generated::cook(
                    &gcx,
                    relid,
                    &col.name,
                    col.typid,
                    col.typmod,
                    col.generated,
                    raw,
                )
                .map_err(no_position)?;
                tab.cur = tab.cur.set_default_gen(
                    x,
                    relid,
                    attnum,
                    Some((&c.adbin, &c.deps)),
                    col.generated,
                )?;
                if col.generated == b's' {
                    tab.rewrite = true;
                    tab.rewrite_reason |= 2;
                    tab.gen_attnums.push(attnum);
                    tab.newvals.push((attnum, c.expr));
                } else if col.generated == b'v' {
                    // stock queues a new value for it too (but never rewrites)
                    let reltype = tab.cur.rel(relid).map_or(0, |r| r.reltype);
                    let ccx = cx.with_cat(&tab.cur);
                    crate::typealter::find_composite_type_dependencies(&ccx, ctx, reltype, relid)?;
                }
            }
            for child in children {
                let cmd = ast::AlterTableCmd {
                    subtype: T::AddColumn,
                    def: Some(Node::ColumnDef(Box::new(def.clone()))),
                    ..Default::default()
                };
                ctx.xact.command_counter_increment()?;
                tab.cur = recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?;
            }
            if let Some(e) = eff_default {
                tab.newvals.push((attnum, e));
            } else if let Some(e) = domain_null {
                tab.rewrite = true;
                tab.rewrite_reason |= 2;
                tab.newvals.push((attnum, e));
            }
            if missing.is_none() && not_null {
                tab.verify_not_null = true;
            }
            // The children get the parent's (inherited) constraint.
            if not_null && !tab.recursing {
                let name = def
                    .constraints
                    .iter()
                    .find(|c| c.contype == ConstrType::NotNull)
                    .and_then(|c| c.conname.clone());
                passes[7].push(Work::AddNotNull {
                    col: def.colname.clone(),
                    name,
                    propagate: true,
                    set: false,
                    pk: false,
                    not_valid: false,
                });
            }
            // CHECK, PRIMARY KEY and UNIQUE of the column definition (the
            // children get theirs from the CHECK's own recursion).
            if !tab.recursing {
                let mut tc = crate::constraints::TableConstraints::default();
                let folded = crate::constraints::constraint_attrs(cx, &def.constraints)?;
                crate::constraints::collect_column(cx, &def.colname, &folded, &mut tc)?;
                let rv = ast::RangeVar {
                    inh: tab.recurse,
                    ..crate::constraints::rangevar_of(&tab.cur, relid)
                };
                for c in tc.checks {
                    passes[9].push(Work::AddCheck(c));
                }
                for c in &tc.index_cons {
                    if c.contype == ConstrType::Primary {
                        passes[7].push(Work::AddNotNull {
                            col: def.colname.clone(),
                            name: None,
                            propagate: true,
                            set: false,
                            pk: true,
                            not_valid: false,
                        });
                    }
                    let stmt = crate::constraints::index_stmt(cx, c, &rv, None)?;
                    passes[8].push(Work::AddIndex(stmt));
                }
                // transformFKConstraints: no check if the column starts out NULL.
                let skip = !def
                    .constraints
                    .iter()
                    .any(|c| c.contype == ConstrType::Default);
                for mut c in tc.fkeys {
                    if skip {
                        c.skip_validation = true;
                        c.initially_valid = c.is_enforced;
                    }
                    passes[10].push(Work::AddForeignKey(c));
                }
            }
        }
        Work::AddNotNull {
            col,
            name,
            propagate,
            set,
            pk,
            not_valid,
        } => {
            let attnum = find(&tab.cur, &col)?;
            let recurse = tab.recurse || pk;
            // ATExecSetNotNull: an existing constraint is only adjusted.
            if let Some(con) = tab.cur.not_null_constraint(relid, attnum).cloned() {
                // SET NOT NULL: ATExecSetNotNull; ADD CONSTRAINT:
                // catalog/pg_constraint.c AdjustNotNullInheritance
                if (!propagate && !con.connoinherit)
                    || (propagate && con.connoinherit && tab.recurse)
                {
                    return Err(if set {
                        error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "cannot change NO INHERIT status of NOT NULL constraint \"%s\" on relation \"%s\"",
                            &con.conname,
                            &relname
                        )
                    } else {
                        error!(
                            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            "cannot change NO INHERIT status of NOT NULL constraint \"%s\" on relation \"%s\"",
                            &con.conname,
                            &relname
                        )
                        .hint(
                            "You might need to make the existing constraint inheritable using %s.",
                            errors::args!["ALTER TABLE ... ALTER CONSTRAINT ... INHERIT"],
                        )
                    });
                }
                if !set && !not_valid && !con.convalidated {
                    return Err(incompatible_not_valid(&con.conname, &relname));
                }
                if !tab.recursing
                    && let Some(n) = &name
                    && *n != con.conname
                {
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "cannot create not-null constraint \"%s\" on column \"%s\" of table \"%s\"",
                        n,
                        &col,
                        &relname
                    )
                    .detail(
                        "A not-null constraint named \"%s\" already exists for this column.",
                        errors::args![&con.conname],
                    ));
                }
                if !propagate {
                    return Ok(());
                }
                // SET NOT NULL validates an invalid local constraint.
                if set && !tab.recursing && con.conislocal && !con.convalidated {
                    let flags = (tab.recurse, false);
                    tab.cur = crate::constraints::validate_constraint(
                        ctx,
                        &tab.cur,
                        relid,
                        &con.conname,
                        flags,
                        (&mut tab.verify, &mut tab.verify_fks),
                    )?;
                    return Ok(());
                }
                let state = if tab.recursing {
                    (con.conislocal, con.coninhcount + 1, con.connoinherit)
                } else {
                    (true, con.coninhcount, con.connoinherit)
                };
                if state != (con.conislocal, con.coninhcount, con.connoinherit) {
                    tab.cur = tab.cur.set_constraint_state(x, con.oid, state, false)?;
                }
                return Ok(());
            }
            let children = if propagate {
                tab.cur.inheritance_children(relid)
            } else {
                Vec::new()
            };
            // ONLY: SET NOT NULL makes it NO INHERIT, except on a
            // partitioned table.
            let no_inherit = !recurse && !children.is_empty();
            if no_inherit {
                let e = error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "constraint must be added to child tables too"
                );
                if !set {
                    return Err(e);
                }
                if tab.cur.rel(relid).is_some_and(|r| r.relkind == b'p') {
                    return Err(e.hint("Do not specify the ONLY keyword.", vec![]));
                }
            }
            let nsp = tab.cur.rel(relid).unwrap().relnamespace;
            let name = match name {
                Some(n) => {
                    if (tab.cur.constraints_of(relid)).any(|k| k.conname == n && k.contypid == 0) {
                        return Err(error!(
                            sqlstate::DUPLICATE_OBJECT,
                            "constraint \"%s\" for relation \"%s\" already exists", &n, &relname
                        ));
                    }
                    n
                }
                None => tab
                    .cur
                    .choose_constraint_name(&relname, &col, "not_null", nsp, &[]),
            };
            let had = tab.cur.attribute(relid, attnum).unwrap().attnotnull;
            tab.cur = tab.cur.add_not_null(x, relid, attnum, &name)?;
            if not_valid {
                let con = tab.cur.not_null_constraint(relid, attnum).unwrap().oid;
                x.command_counter_increment()?;
                tab.cur = tab.cur.set_convalidated(x, con, false)?;
            } else if !had {
                // NotNullImpliedByRelConstraints
                let a = tab.cur.attribute(relid, attnum).unwrap();
                let test = Expr::NullTest(crate::nodes::NullTest {
                    arg: Box::new(var(1, attnum, a.atttypid, a.atttypmod, a.attcollation)),
                    nulltesttype: ast::NullTestType::IsNotNull,
                    argisrow: false,
                    location: crate::nodes::Loc(-1),
                });
                if constraint_implied_by_rel(&tab.cur, relid, &[test], Vec::new())? {
                    ctx.xact.notice(report!(
                        Debug1,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "existing constraints on column \"%s.%s\" are sufficient to prove that it does not contain nulls",
                        &relname,
                        &a.attname
                    ));
                } else {
                    tab.verify_not_null = true;
                }
            }
            // ADD CONSTRAINT ... NOT NULL NO INHERIT
            if !propagate {
                let con = tab.cur.not_null_constraint(relid, attnum).unwrap().oid;
                x.command_counter_increment()?;
                tab.cur = tab
                    .cur
                    .set_constraint_state(x, con, (true, 0, true), false)?;
            }
            if propagate && (tab.recursing || no_inherit) {
                let con = tab.cur.not_null_constraint(relid, attnum).unwrap().oid;
                let state = if no_inherit {
                    (true, 0, true)
                } else {
                    (false, 1, false)
                };
                x.command_counter_increment()?;
                tab.cur = tab.cur.set_constraint_state(x, con, state, false)?;
            }
            if propagate && recurse {
                for child in children {
                    x.command_counter_increment()?;
                    let mut cmd = not_null_cmd(&name, &col, set);
                    if not_valid && let Some(Node::Constraint(c)) = &mut cmd.def {
                        c.skip_validation = true;
                        c.initially_valid = false;
                    }
                    tab.cur = recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?;
                }
            }
        }
        Work::ReAdd(r) => rebuild::exec(cx, ctx, tab, r, notices)?,
        Work::PkNotNull { col, inh } => {
            if pk_needs_not_null(&tab.cur, relid, &col, inh)? {
                passes[7].push(Work::AddNotNull {
                    col,
                    name: None,
                    propagate: true,
                    set: false,
                    pk: true,
                    not_valid: false,
                });
            }
        }
        Work::ReAddNotNull {
            attnum,
            name,
            comment,
        } => {
            tab.cur = tab.cur.add_not_null(x, relid, attnum, &name)?;
            if let Some(text) = comment
                && let Some(c) = tab.cur.not_null_constraint(relid, attnum)
            {
                x.command_counter_increment()?;
                tab.cur.set_comment(x, 2606, c.oid, 0, Some(&text))?;
            }
        }
        Work::ReAddStatistics(r) => {
            let cur = copy(&tab.cur);
            let ccx = Cx {
                cat: &cur,
                sp: cx.sp,
                sql: cx.sql,
                dt: cx.dt,
                params: cx.params,
                warnings: Default::default(),
                opened: Default::default(),
            };
            if let Some(n) = crate::statscmds::recreate(&ccx, ctx, &r, notices)? {
                tab.cur = n;
            }
        }
        Work::Default { col, raw } => {
            let attnum = find(&tab.cur, col)?;
            if let Some(a) = tab.cur.attribute(relid, attnum)
                && a.attgenerated != 0
            {
                let e = error!(
                    sqlstate::SYNTAX_ERROR,
                    "column \"%s\" of relation \"%s\" is a generated column", col, &relname
                );
                return Err(if raw.is_some() {
                    e.hint(
                        "Use %s instead.",
                        errors::args!["ALTER TABLE ... ALTER COLUMN ... SET EXPRESSION"],
                    )
                } else if a.attgenerated == b's' {
                    e.hint(
                        "Use %s instead.",
                        errors::args!["ALTER TABLE ... ALTER COLUMN ... DROP EXPRESSION"],
                    )
                } else {
                    e
                });
            }
            let new = match raw {
                Some(raw) => {
                    let a = tab.cur.attribute(relid, attnum).unwrap().clone();
                    let pcx = Cx {
                        cat: &tab.cur,
                        sp: cx.sp,
                        dt: cx.dt,
                        sql: cx.sql,
                        params: None,
                        warnings: Default::default(),
                        opened: Default::default(),
                    };
                    let mut ps = ParseState::new(&pcx);
                    cook_default(&mut ps, raw, col, a.atttypid, a.atttypmod).map_err(no_position)?
                }
                None => None,
            };
            let deps = match &new {
                Some(e) => expr_references(&tab.cur, e)?,
                None => Vec::new(),
            };
            // AddRelationNewConstraints
            crate::aclchk::check_usage_on_types(ctx, &tab.cur, &deps)?;
            let adbin = new.as_ref().map(node_to_string);
            tab.cur =
                tab.cur
                    .set_default(x, relid, attnum, adbin.as_deref().map(|b| (b, &deps[..])))?;
            // ATSimpleRecursion
            if tab.recurse {
                for child in tab.cur.inheritance_children(relid) {
                    let cmd = ast::AlterTableCmd {
                        subtype: T::ColumnDefault,
                        name: Some(col.to_string()),
                        def: raw.cloned(),
                        ..Default::default()
                    };
                    ctx.xact.command_counter_increment()?;
                    tab.cur = recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?;
                }
            }
        }
        Work::SetExpression { col, raw } => {
            let a = tab
                .cur
                .attribute_by_name(relid, col)
                .cloned()
                .ok_or_else(|| no_column(col))?;
            if a.attnum <= 0 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter system column \"%s\"", col
                ));
            }
            if a.attgenerated == 0 {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "column \"%s\" of relation \"%s\" is not a generated column", col, &relname
                ));
            }
            // a change of expression could inject expressions a row filter
            // doesn't allow
            if a.attgenerated == b'v'
                && !crate::publicationcmds::relation_publications(&tab.cur, relid, false).is_empty()
            {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "ALTER TABLE / SET EXPRESSION is not supported for virtual generated columns in tables that are part of a publication"
                )
                .detail(
                    "Column \"%s\" of relation \"%s\" is a virtual generated column.",
                    errors::args![col.to_string(), relname.clone()],
                ));
            }
            let pcx = Cx {
                cat: &tab.cur,
                sp: cx.sp,
                dt: cx.dt,
                sql: cx.sql,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            let c = crate::generated::cook(
                &pcx,
                relid,
                col,
                a.atttypid,
                a.atttypmod,
                a.attgenerated,
                raw,
            )
            .map_err(no_position)?;
            // RememberAllDependentForRebuilding(AT_SetExpression)
            for (class, objid, _) in tab.cur.column_dependents(x, relid, a.attnum)? {
                if class == 1259
                    && !matches!(
                        tab.cur.rel(objid).map(|r| r.relkind),
                        Some(b'i' | b'I' | b'S')
                    )
                {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "unexpected object depending on column: %s",
                        errors::Arg::Msg(crate::typecmds::describe(cx, (class, objid, 0)))
                    ));
                }
            }
            tab.cur = tab.cur.set_default_gen(
                x,
                relid,
                a.attnum,
                Some((&c.adbin, &c.deps)),
                a.attgenerated,
            )?;
            if a.attgenerated == b's' {
                tab.rewrite = true;
                tab.rewrite_reason |= 2;
                tab.gen_attnums.push(a.attnum);
                tab.newvals.push((a.attnum, c.expr));
            } else if a.attnotnull {
                tab.verify_not_null = true;
            }
            // the CHECK constraints using the column are checked again
            let again: Vec<_> = tab
                .cur
                .constraints_of(relid)
                .filter(|k| {
                    k.contype == b'c'
                        && k.contypid == 0
                        && k.conkey.as_ref().is_some_and(|ks| ks.contains(&a.attnum))
                })
                .filter_map(|k| Some((k.conname.clone(), k.conbin.clone()?)))
                .collect();
            for (name, bin) in again {
                tab.verify.push((relid, name, string_to_node(&bin)?));
            }
            // and so are the foreign keys on it
            for k in tab.cur.constraints_of(relid) {
                if k.contype == b'f'
                    && k.conrelid == relid
                    && k.conkey.as_ref().is_some_and(|ks| ks.contains(&a.attnum))
                {
                    tab.verify_fks.push(k.oid);
                }
            }
            if tab.recurse {
                for child in tab.cur.inheritance_children(relid) {
                    let cmd = ast::AlterTableCmd {
                        subtype: T::SetExpression,
                        name: Some(col.to_string()),
                        def: Some(raw.clone()),
                        ..Default::default()
                    };
                    ctx.xact.command_counter_increment()?;
                    tab.cur = recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?;
                }
            }
        }
        Work::DropExpression { col, missing_ok } => {
            let a = tab
                .cur
                .attribute_by_name(relid, col)
                .cloned()
                .ok_or_else(|| no_column(col))?;
            if a.attnum <= 0 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter system column \"%s\"", col
                ));
            }
            if a.attgenerated == b'v' {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "ALTER TABLE / DROP EXPRESSION is not supported for virtual generated columns"
                )
                .detail(
                    "Column \"%s\" of relation \"%s\" is a virtual generated column.",
                    errors::args![col.to_string(), relname.clone()],
                ));
            }
            if a.attgenerated == 0 {
                if !missing_ok {
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "column \"%s\" of relation \"%s\" is not a generated column", col, &relname
                    ));
                }
                notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "column \"%s\" of relation \"%s\" is not a generated column, skipping",
                    col,
                    &relname
                ));
                return Ok(());
            }
            tab.cur = tab.cur.set_default_gen(x, relid, a.attnum, None, 0)?;
            if tab.recurse {
                for child in tab.cur.inheritance_children(relid) {
                    let cmd = ast::AlterTableCmd {
                        subtype: T::DropExpression,
                        name: Some(col.to_string()),
                        missing_ok,
                        ..Default::default()
                    };
                    ctx.xact.command_counter_increment()?;
                    tab.cur = recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?;
                }
            }
        }
        Work::DropNotNull(col) => {
            let a = (tab.cur.attributes(relid).iter())
                .find(|a| a.attname == col && !a.attisdropped)
                .ok_or_else(|| no_column(col))?;
            if !a.attnotnull {
                return Ok(());
            }
            // ATExecDropNotNull: a partition keeps what its parent has
            if tab.cur.rel(relid).is_some_and(|r| r.relispartition) {
                let parent = tab.cur.inheritance_parents(relid)[0];
                if tab
                    .cur
                    .attribute_by_name(parent, col)
                    .is_some_and(|p| p.attnotnull)
                {
                    return Err(error!(
                        sqlstate::INVALID_TABLE_DEFINITION,
                        "column \"%s\" is marked NOT NULL in parent table", col
                    ));
                }
            }
            let attnum = find(&tab.cur, col)?;
            if let Some(k) = tab.cur.not_null_constraint(relid, attnum) {
                let name = k.conname.clone();
                tab.cur = crate::constraints::drop_constraint_rec(
                    ctx,
                    &tab.cur,
                    relid,
                    &name,
                    (tab.recurse, tab.recursing),
                    false,
                    notices,
                )?;
            } else {
                tab.cur = tab.cur.drop_not_null(x, relid, attnum, false)?;
            }
        }
        Work::DropColumn {
            col,
            missing_ok,
            cascade,
        } => {
            let Some(a) = (tab.cur.attributes(relid).iter())
                .find(|a| a.attname == col && !a.attisdropped)
                .cloned()
            else {
                if missing_ok {
                    notices.push(report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "column \"%s\" of relation \"%s\" does not exist, skipping",
                        col,
                        &relname
                    ));
                    return Ok(());
                }
                return Err(no_column(col));
            };
            if a.attnum <= 0 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot drop system column \"%s\"", col
                ));
            }
            if a.attinhcount > 0 && !tab.recursing {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot drop inherited column \"%s\"", col
                ));
            }
            if crate::partition::key_uses(&tab.cur, relid, a.attnum)? {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot drop column \"%s\" because it is part of the partition key of relation \"%s\"",
                    col,
                    &relname
                ));
            }
            if !tab.recurse
                && tab.cur.rel(relid).is_some_and(|r| r.relkind == b'p')
                && !tab.cur.inheritance_children(relid).is_empty()
            {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot drop column from only the partitioned table when partitions exist"
                )
                .hint("Do not specify the ONLY keyword.", errors::args![]));
            }
            // The children's column goes too if this was its only source.
            for child in tab.cur.inheritance_children(relid) {
                let Some(ca) = tab.cur.attribute_by_name(child, col).cloned() else {
                    continue;
                };
                ctx.xact.command_counter_increment()?;
                tab.cur = if tab.recurse && ca.attinhcount == 1 && !ca.attislocal {
                    let cmd = ast::AlterTableCmd {
                        subtype: T::DropColumn,
                        name: Some(col.to_string()),
                        ..Default::default()
                    };
                    recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?
                } else {
                    let local = ca.attislocal || !tab.recurse;
                    (tab.cur).set_column_inheritance(
                        x,
                        child,
                        ca.attnum,
                        ca.attinhcount - 1,
                        local,
                    )?
                };
            }
            ctx.xact.command_counter_increment()?;
            // Foreign keys of other tables referencing the column.
            let fks = crate::fkeys::dependent_fks(&tab.cur, |f| {
                f.confrelid == relid
                    && f.conrelid != relid
                    && f.confkey.as_ref().is_some_and(|k| k.contains(&a.attnum))
            });
            {
                let cur = copy(&tab.cur);
                let ccx = cx.with_cat(&cur);
                let col = (1259, relid, a.attnum as i32);
                if let Some(c) =
                    crate::fkeys::drop_dependent_fks(&ccx, ctx, col, col, &fks, cascade, notices)?
                {
                    tab.cur = c;
                }
            }
            // Triggers using the column block the drop or go with it
            // (performDeletion of the column).
            if (tab.cur.triggers(relid).iter())
                .any(|t| t.tgattr.contains(&a.attnum) || t.tgqual.is_some())
                || crate::generated::used_by_generated(&tab.cur, relid, a.attnum)
                || !tab.cur.rows.policy.is_empty()
                || tab
                    .cur
                    .column_dependents(x, relid, a.attnum)?
                    .iter()
                    .any(|d| {
                        d.0 == 2618
                            || (d.0 == 2606
                                && tab.cur.constraint(d.1).is_some_and(|c| {
                                    c.contypid != 0 || c.conrelid != 0 && c.conrelid != relid
                                }))
                    })
                || (tab.cur.rows.publication_rel.iter()).any(|r| r.prrelid == relid)
            {
                let cur = copy(&tab.cur);
                let ccx = Cx {
                    cat: &cur,
                    sp: cx.sp,
                    sql: cx.sql,
                    dt: cx.dt,
                    params: cx.params,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                let root = (1259, relid, a.attnum as i32);
                tab.cur = crate::typecmds::perform_deletion(&ccx, ctx, &[root], cascade, notices)?;
            } else {
                tab.cur = tab.cur.drop_column(x, relid, a.attnum)?;
            }
        }
        Work::AlterType {
            col,
            def,
            attnum,
            t,
            transform,
        } => {
            let now = tab.cur.attribute(relid, attnum).unwrap().clone();
            let was = tab.old.attribute(relid, attnum).unwrap();
            if now.atttypid != was.atttypid || now.atttypmod != was.atttypmod {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter type of column \"%s\" twice", col
                ));
            }
            // a virtual generated column stores nothing (ATPrepAlterColumnType)
            if now.attgenerated != b'v'
                && requires_rewrite(
                    &tab.cur,
                    &ctx.dt.timezone,
                    &transform,
                    attnum,
                    was.atttypmod,
                )
            {
                tab.rewrite = true;
                tab.rewrite_reason |= 4;
            }
            if let Some(d) = crate::publicationcmds::where_clause_user(&tab.cur, relid, attnum) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter type of a column used by a publication WHERE clause"
                )
                .detail(
                    "%s depends on column \"%s\".",
                    errors::args![d, col.to_string()],
                ));
            }
            // RememberAllDependentForRebuilding: a generated column using it.
            if let Some(g) = crate::generated::user_of(&tab.cur, relid, attnum) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter type of a column used by a generated column"
                )
                .detail(
                    "Column \"%s\" is used by generated column \"%s\".",
                    errors::args![col.to_string(), g],
                ));
            }
            // The default, re-coerced to the new type.
            let default = match tab.cur.attrdef(relid, attnum) {
                Some(d) => {
                    let e = strip_implicit(string_to_node(&d.adbin)?);
                    let from = e.typ();
                    let pcx = Cx {
                        cat: &tab.cur,
                        sp: cx.sp,
                        dt: cx.dt,
                        sql: cx.sql,
                        params: None,
                        warnings: Default::default(),
                        opened: Default::default(),
                    };
                    // No collation pass here, as in stock.
                    let Some(e) = pcx.coerce_to_target_type(
                        e,
                        from,
                        t.typid,
                        t.typmod,
                        CoercionContext::Assignment,
                        CoercionForm::ImplicitCast,
                        -1,
                    )?
                    else {
                        return Err(if now.attgenerated != 0 {
                            error!(
                                sqlstate::DATATYPE_MISMATCH,
                                "generation expression for column \"%s\" cannot be cast automatically to type %s",
                                col,
                                pcx.format_type(t.typid)
                            )
                        } else {
                            error!(
                                sqlstate::DATATYPE_MISMATCH,
                                "default for column \"%s\" cannot be cast automatically to type %s",
                                col,
                                pcx.format_type(t.typid)
                            )
                        });
                    };
                    Some(e)
                }
                None => None,
            };
            // ATPrepAlterColumnType: no rewrite will check for stored values
            // of the row type
            if now.attgenerated == b'v' || tab.cur.rel(relid).is_some_and(|r| r.relkind == b'p') {
                let reltype = tab.cur.rel(relid).map_or(0, |r| r.reltype);
                let ccx = cx.with_cat(&tab.cur);
                crate::typealter::find_composite_type_dependencies(&ccx, ctx, reltype, relid)?;
            }
            // RememberAllDependentForRebuilding
            rebuild::remember(cx, ctx, tab, attnum, col)?;
            crate::statscmds::remember_for_rebuild(
                ctx,
                &tab.cur,
                relid,
                attnum,
                &mut tab.stats_rebuild,
            )?;
            if let Some(c) = tab.cur.not_null_constraint(relid, attnum) {
                readd.push((attnum, c.conname.clone()));
            }
            tab.cur = tab
                .cur
                .alter_column_type(x, relid, attnum, &t, tab.rewrite)?;
            tab.newvals.push((attnum, transform));
            if let Some(e) = default {
                x.command_counter_increment()?;
                let deps = crate::indexcmds::deps_of(&tab.cur, relid, &e)?;
                let adbin = node_to_string(&e);
                tab.cur = tab
                    .cur
                    .set_default(x, relid, attnum, Some((&adbin, &deps)))?;
            }
            // ATPrepAlterColumnType's recursion: every inheritor once, with
            // the number of parents it has inside the hierarchy
            if tab.recurse {
                let all = tab.old.find_all_inheritors(relid);
                for &child in all.iter().skip(1) {
                    let numparents = (tab.old.inheritance_parents(child).iter())
                        .filter(|p| all.contains(p))
                        .count();
                    let cname = tab.cur.rel(child).map_or("", |r| r.relname.as_str());
                    let Some(ca) = tab.cur.attribute_by_name(child, col) else {
                        return Err(error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column \"%s\" of relation \"%s\" does not exist", col, cname
                        ));
                    };
                    if ca.attinhcount as usize > numparents {
                        return Err(error!(
                            sqlstate::INVALID_TABLE_DEFINITION,
                            "cannot alter inherited column \"%s\" of relation \"%s\"", col, cname
                        ));
                    }
                    let cmd = ast::AlterTableCmd {
                        subtype: T::AlterColumnType,
                        name: Some(col.to_string()),
                        def: Some(Node::ColumnDef(Box::new(def.clone()))),
                        ..Default::default()
                    };
                    x.command_counter_increment()?;
                    tab.cur =
                        recurse_child_as(cx, ctx, &tab.cur, child, cmd, notices, (false, false))?;
                }
            }
        }
        Work::AttOptions(col, defs, reset) => {
            let Some(att) = (tab.cur.attribute_by_name(relid, col)).filter(|a| !a.attisdropped)
            else {
                return Err(no_column(col));
            };
            if att.attnum <= 0 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot alter system column \"%s\"", col
                ));
            }
            let attnum = att.attnum;
            let old = tab.cur.attribute_options(x, relid, attnum, "attoptions")?;
            // ignore a spuriously passed reserved version (the DEBUG1 message is not sent)
            let defs: Vec<_> = (defs.into_iter())
                .filter(|d| d.defnamespace.is_some() || d.defname != "pg_attver")
                .collect();
            // transformRelOptions with no valid namespaces (reloptions.c)
            if !reset && let Some(ns) = defs.iter().find_map(|d| d.defnamespace.as_ref()) {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized parameter namespace \"%s\"", ns
                ));
            }
            // transformRelOptions, then attribute_reloptions's validation
            // (without the reserved version item)
            let mut items: Vec<String> = (old.iter())
                .filter(|o| {
                    !defs
                        .iter()
                        .any(|d| d.defname == o.split('=').next().unwrap_or(""))
                })
                .cloned()
                .collect();
            if !reset {
                for d in &defs {
                    items.push(format!("{}={}", d.defname, crate::utility::option_value(d)));
                }
            }
            let user: Vec<String> = (items.iter())
                .filter(|o| !o.starts_with("pg_attver="))
                .cloned()
                .collect();
            crate::utility::reloptions_for(&user, &[], false, &|n| match n {
                "n_distinct" | "n_distinct_inherited" => Some((b'r', -1.0, f64::MAX)),
                _ => None,
            })?;
            tab.cur
                .set_att_text_array(x, relid, attnum, "attoptions", &items)?;
            // ATSimpleRecursion
            if tab.recurse {
                for child in tab.cur.inheritance_children(relid) {
                    let cmd = ast::AlterTableCmd {
                        subtype: if reset {
                            T::ResetOptions
                        } else {
                            T::SetOptions
                        },
                        name: Some(col.to_string()),
                        def: Some(Node::List(
                            defs.iter()
                                .map(|d| Node::DefElem(Box::new(d.clone())))
                                .collect(),
                        )),
                        ..Default::default()
                    };
                    x.command_counter_increment()?;
                    tab.cur = recurse_child(cx, ctx, &tab.cur, child, cmd, notices)?;
                }
            }
        }
        Work::FdwOptions(defs) => {
            tab.cur = crate::foreigncmds::alter_foreign_table_options(&tab.cur, ctx, relid, &defs)?;
        }
        Work::ColumnFdwOptions(col, defs) => {
            tab.cur =
                crate::foreigncmds::alter_column_fdw_options(&tab.cur, ctx, relid, col, &defs)?;
        }
        Work::Owner(owner) => {
            let r = tab.cur.rel(relid).unwrap();
            if r.relowner != owner && !ctx.superuser {
                // matches tablecmds.c ATExecChangeOwner
                if !crate::aclchk::owns(ctx, r.relowner) {
                    return Err(not_owner(r.relkind, &relname));
                }
                crate::foreigncmds::check_can_set_role(ctx, owner)?;
                let ns = r.relnamespace;
                if !tab
                    .cur
                    .object_aclcheck(2615, ns, owner, catalog::ACL_CREATE)
                {
                    let nsname = tab.cur.namespace(ns).map_or("", |n| n.nspname.as_str());
                    return Err(crate::aclchk::aclcheck_error(ObjectType::Schema, nsname));
                }
            }
            tab.cur = tab.cur.change_owner(x, relid, owner)?;
        }
        Work::Partition(pc, subtype) => {
            let finalize = subtype == T::DetachPartitionFinalize;
            tab.cur = match subtype {
                T::AttachPartition => {
                    crate::partcmds::attach_partition(cx, ctx, &tab.cur, relid, pc)?
                }
                _ => crate::partcmds::detach_partition(cx, ctx, &tab.cur, relid, pc, finalize)?,
            };
        }
        Work::Inherit(rv, add) => {
            tab.cur = match add {
                true => crate::inherit::add_inherit(cx, ctx, &tab.cur, relid, rv)?,
                false => crate::inherit::drop_inherit(cx, ctx, &tab.cur, relid, rv)?,
            };
        }
        Work::Options { defs, reset } => {
            let have = tab.cur.reloptions(x, relid)?;
            let opts = match tab.cur.rel(relid).unwrap().relkind {
                b'v' => crate::view::alter_view_options(cx, &tab.cur, relid, &have, &defs, reset)?,
                b'i' | b'I' => {
                    use storage::{brin, gin, gist, hash, spgist};
                    let am = tab.cur.rel_am(relid);
                    let ext = crate::extam::am_of(&tab.cur, relid).map(crate::extam::option_kind);
                    crate::utility::reloptions_for(
                        &have,
                        &defs,
                        reset,
                        match (am, &ext) {
                            (_, Some(o)) => o,
                            (gin::GIN_AM_OID, _) => &crate::indexcmds::gin_option,
                            (gist::GIST_AM_OID, _) => &crate::indexcmds::gist_option,
                            (hash::HASH_AM_OID | spgist::SPGIST_AM_OID, _) => {
                                &crate::indexcmds::hash_option
                            }
                            (brin::BRIN_AM_OID, _) => &crate::indexcmds::brin_option,
                            _ => &crate::indexcmds::btree_option,
                        },
                    )?
                }
                b'p' => {
                    if !defs.is_empty() && !reset {
                        return Err(error!(
                            sqlstate::WRONG_OBJECT_TYPE,
                            "cannot specify storage parameters for a partitioned table"
                        )
                        .hint(
                            "Specify storage parameters for its leaf partitions instead.",
                            vec![],
                        ));
                    }
                    have.clone()
                }
                _ => reloptions(&have, &defs, reset)?,
            };
            tab.cur = tab.cur.set_reloptions(x, relid, &opts)?;
            // ATExecSetRelOptions: the toast. options go to the TOAST table
            let toast = tab.cur.rel(relid).unwrap().reltoastrelid;
            if toast != 0 {
                crate::lockcmds::lock_rel(ctx, toast, tab.lockmode)?;
            }
            if toast != 0 && defs.iter().any(|d| d.defnamespace.is_some()) {
                let have = tab.cur.reloptions(x, toast)?;
                let opts = crate::utility::toast_reloptions(&have, &defs, reset)?;
                tab.cur = tab.cur.set_reloptions(x, toast, &opts)?;
            }
        }
        Work::AddCheck(c) => {
            let mut verify = Vec::new();
            tab.cur = crate::constraints::add_check_rec(
                cx,
                ctx,
                &tab.cur,
                relid,
                &c,
                (tab.recurse, tab.recursing),
                false,
                &mut verify,
            )?;
            tab.verify.extend(verify);
        }
        Work::AddIndex(stmt) => {
            // ATExecAddIndex: skip_build when the table is rewritten (phase 3
            // builds every index).
            let pcx = Cx {
                cat: &tab.cur,
                sp: cx.sp,
                sql: cx.sql,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
                dt: cx.dt,
            };
            let build = !tab.rewrite;
            if let Some(next) = crate::indexcmds::define_index_with(
                &pcx, &stmt, ctx, notices, true, None, build, true,
            )? {
                tab.cur = next;
            }
        }
        Work::UsingIndex(c, ix) => {
            // ALTER TYPE in the same command may have made the index again
            let nsp = tab.cur.rel(relid).map_or(0, |r| r.relnamespace);
            let ix = match &c.indexname {
                Some(n) if tab.cur.index(ix).is_none() => {
                    tab.cur.rel_by_name(n, nsp).map_or(ix, |r| r.oid)
                }
                _ => ix,
            };
            tab.cur = crate::constraints::constraint_using_index(ctx, &tab.cur, relid, ix, &c)?;
        }
        Work::DropConstraint {
            name,
            missing_ok,
            cascade,
        } => {
            // ATCheckPartitionsNotInUse
            if tab.cur.rel(relid).is_some_and(|r| r.relkind == b'p') {
                for p in tab.cur.find_all_inheritors(relid).into_iter().skip(1) {
                    crate::trigger::check_not_in_use(ctx, p, "ALTER TABLE")?;
                }
            }
            // Foreign keys using a PRIMARY KEY or UNIQUE constraint's index.
            // The referenced table of a foreign key (CheckAlterTableIsSafe).
            if let Some(f) = (tab.cur.constraints_of(relid))
                .find(|k| k.conname == name && k.contypid == 0 && k.contype == b'f')
                && f.confrelid != relid
            {
                crate::trigger::check_not_in_use(ctx, f.confrelid, "ALTER TABLE")?;
            }
            let pk = (tab.cur.constraints_of(relid))
                .find(|k| k.conname == name && k.contypid == 0 && matches!(k.contype, b'p' | b'u'))
                .cloned();
            if let Some(k) = pk {
                let fks = crate::fkeys::dependent_fks(&tab.cur, |f| f.conindid == k.conindid);
                let cur = copy(&tab.cur);
                let ccx = cx.with_cat(&cur);
                let root = (2606, k.oid, 0);
                let via = (1259, k.conindid, 0);
                if let Some(c) =
                    crate::fkeys::drop_dependent_fks(&ccx, ctx, root, via, &fks, cascade, notices)?
                {
                    tab.cur = c;
                }
            }
            // Views and the like that rest on a key constraint
            // (performDeletion of the constraint).
            let keyed = (tab.cur.constraints_of(relid))
                .find(|k| k.conname == name && k.contypid == 0 && matches!(k.contype, b'p' | b'u'))
                .map(|k| (2606, k.oid, 0));
            if let Some(root) = keyed {
                let plan = tab.cur.find_dependent_objects(ctx.xact, &[root], true)?.0;
                let direct: Vec<_> = (plan.objects.iter())
                    .filter(|(_, from, k)| *k == b'n' && *from == Some(root))
                    .map(|(o, _, _)| *o)
                    .collect();
                if !direct.is_empty() {
                    let cur = copy(&tab.cur);
                    let ccx = cx.with_cat(&cur);
                    if !cascade {
                        // the error (the constraint isn't a root the deleter can drop)
                        crate::typecmds::perform_deletion(&ccx, ctx, &[root], false, notices)?;
                    }
                    // the NOTICE for everything that goes with the constraint
                    let all: Vec<_> = (plan.objects.iter())
                        .filter(|(_, _, k)| *k == b'n')
                        .map(|(o, _, _)| crate::typecmds::describe(&ccx, *o))
                        .collect();
                    let mut lines = all.iter().map(|m| {
                        errors::Arg::Msg(errors::Msg {
                            id: "drop cascades to %s",
                            args: vec![errors::Arg::Msg(m.clone())],
                        })
                    });
                    if all.len() == 1 {
                        notices.push(report!(
                            Notice,
                            sqlstate::SUCCESSFUL_COMPLETION,
                            "drop cascades to %s",
                            errors::Arg::Msg(all[0].clone())
                        ));
                    } else {
                        let first = lines.next().unwrap();
                        let detail = lines.fold(first, |d, l| {
                            errors::Arg::Msg(errors::Msg {
                                id: "%s\n%s",
                                args: vec![d, l],
                            })
                        });
                        notices.push(
                            report!(
                                Notice,
                                sqlstate::SUCCESSFUL_COMPLETION,
                                "drop cascades to %d other objects",
                                all.len() as i32
                            )
                            .detail("%s", vec![detail]),
                        );
                    }
                    // ponytail: no 100-line cap on the DETAIL here (perform_deletion has one)
                    tab.cur = crate::typecmds::perform_deletion(
                        &ccx,
                        ctx,
                        &direct,
                        true,
                        &mut Vec::new(),
                    )?;
                }
            }
            tab.cur = crate::constraints::drop_constraint_rec(
                ctx,
                &tab.cur,
                relid,
                name,
                (tab.recurse, tab.recursing),
                missing_ok,
                notices,
            )?;
        }
        Work::AddForeignKey(c) => {
            let cur = copy(&tab.cur);
            let ccx = cx.with_cat(&cur);
            let (next, verify) =
                crate::fkeys::add_foreign_key(&ccx, ctx, &cur, relid, &c, tab.recurse)?;
            tab.cur = next;
            tab.verify_fks.extend(verify);
        }
        Work::Trigger {
            name,
            fires,
            skip_system,
        } => {
            tab.cur = crate::trigger::enable_disable(
                ctx,
                &tab.cur,
                relid,
                name,
                fires,
                skip_system,
                tab.recurse,
            )?;
        }
        Work::AlterConstraint(c) => altertable::alter_constraint(cx, ctx, tab, c, notices)?,
        Work::ReplicaIdentity(r) => altertable::replica_identity(ctx, tab, r)?,
        Work::ColumnOption(o) => altertable::column_options(cx, ctx, tab, o, notices)?,
        Work::ClusterOn(n) => altertable::cluster_on(ctx, tab, n)?,
        Work::AddOf(t) => altertable::add_of(cx, ctx, tab, t)?,
        Work::DropOf => altertable::drop_of(ctx, tab)?,
        Work::SetAccessMethod(am) => {
            tab.cur = tab.cur.set_relam(ctx.xact, relid, am)?;
            if tab.cur.rel(relid).is_some_and(|r| r.relkind != b'p') {
                tab.rewrite = true;
                tab.rewrite_reason |= 8; // AT_REWRITE_ACCESS_METHOD
            }
        }
        Work::SetPersistence(p) => altertable::set_persistence(ctx, tab, p)?,
        Work::Nothing => {}
        Work::RowSecurity { force, on } => {
            tab.cur = tab.cur.set_row_security(ctx.xact, relid, force, on)?;
        }
        Work::Rule { name, fires } => {
            tab.cur = crate::rulecmds::enable_disable_rule(&tab.cur, ctx, relid, name, fires)?;
        }
        Work::ValidateConstraint(name) => {
            tab.cur = crate::constraints::validate_constraint(
                ctx,
                &tab.cur,
                relid,
                name,
                (tab.recurse, tab.recursing),
                (&mut tab.verify, &mut tab.verify_fks),
            )?;
        }
    }
    Ok(())
}

/// New CHECK constraints of `tab` and its children (`tab.verify`) against
/// their rows as they are now.
fn verify_new_checks(ctx: &QueryCtx, tab: &Altered) -> Result<()> {
    if tab.verify.is_empty() {
        return Ok(());
    }
    ctx.xact.command_counter_increment()?;
    let mut done: Vec<Oid> = Vec::new();
    for (rel, _, _) in &tab.verify {
        if done.contains(rel) {
            continue;
        }
        done.push(*rel);
        // a foreign table has no rows to check
        if tab.cur.rel(*rel).is_some_and(|r| r.relkind == b'f') {
            continue;
        }
        let quals: Vec<(String, Expr)> = (tab.verify.iter())
            .filter(|v| v.0 == *rel)
            .map(|v| (v.1.clone(), v.2.clone()))
            .collect();
        crate::constraints::verify_checks(&tab.cur, ctx, *rel, &quals)?;
    }
    Ok(())
}

/// Phase 3: rewrite the table into a new file computing the new values,
/// or check the rows against new NOT NULL constraints.
fn phase3(cx: &Cx, ctx: &QueryCtx, tab: &mut Altered) -> Result<()> {
    let relid = tab.relid;
    let x = ctx.xact;
    // ATRewriteTables: a partitioned table has no rows of its own (its
    // partitions were altered and checked themselves, but the CHECK
    // constraints added through it are checked here).
    if tab.old.rel(relid).is_some_and(|r| r.relkind == b'p') {
        // ATExecSetTableSpaceNoStorage
        if let Some(spc) = tab.new_tablespace {
            x.command_counter_increment()?;
            altertable::set_tablespace(ctx, tab, spc)?;
        }
        verify_new_checks(ctx, tab)?;
        return verify_new_fks(ctx, tab);
    }
    // A foreign table has no rows to rewrite or check.
    if tab.old.rel(relid).is_some_and(|r| r.relkind == b'f') {
        return Ok(());
    }
    // New column values or a column rewrite would change stored composites
    // of this row type (the DEFAULT_VAL | COLUMN_REWRITE reasons).
    if !tab.newvals.is_empty() || tab.rewrite_reason & (2 | 4) != 0 {
        let reltype = tab.old.rel(relid).map_or(0, |r| r.reltype);
        if reltype != 0 {
            let cx = cx.with_cat(&tab.cur);
            crate::typealter::find_composite_type_dependencies(&cx, ctx, reltype, relid)?;
        }
    }
    // ATRewriteTable's ExecPrepareExpr of the new values: EXECUTE checks
    for (_, e) in &tab.newvals {
        crate::aclchk::check_expr_funcs(&tab.cur, ctx.role, ctx.superuser, e)?;
    }
    if tab.rewrite {
        crate::evtrig::table_rewrite(ctx, relid, tab.rewrite_reason)?;
        if tab.old.rel(relid).is_some_and(|r| r.relpersistence == b't')
            && others_temp(tab.old, ctx, relid)
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot rewrite temporary tables of other sessions"
            ));
        }
        // RelationIsUsedAsCatalogTable
        if let Some(r) = tab.old.rel(relid)
            && (r.reloptions.iter().flatten()).any(|o| {
                o.split_once('=').is_some_and(|(n, v)| {
                    n == "user_catalog_table" && types::parse_bool(v) == Some(true)
                })
            })
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot rewrite table \"%s\" used as a catalog table",
                r.relname.as_str()
            ));
        }
        // The new row: kept columns read from the old row, changed and
        // added ones computed.
        let natts = tab.cur.columns(relid).len();
        let mut tlist = Vec::new();
        let mut slots: Vec<Option<usize>> = vec![None; natts];
        for a in tab.cur.columns(relid) {
            if a.attisdropped {
                continue;
            }
            let i = a.attnum as usize - 1;
            let e = match tab.newvals.iter().rev().find(|v| v.0 == a.attnum) {
                Some((_, e)) if tab.gen_attnums.contains(&a.attnum) => {
                    let mut e = e.clone();
                    subst_new_values(&mut e, tab, a.attnum);
                    e
                }
                Some((_, e)) => e.clone(),
                None if tab
                    .old
                    .attribute(relid, a.attnum)
                    .is_some_and(|o| !o.attisdropped) =>
                {
                    column_var(tab.old, relid, a.attnum)
                }
                None => continue, // added without a default: NULL
            };
            slots[i] = Some(tlist.len());
            tlist.push(e);
        }
        // matches tablecmds.c ATRewriteTable notnull_virtual_attrs: a
        // VIRTUAL NOT NULL column's expression is evaluated over the new row
        let mut virt_nn = Vec::new();
        for a in tab.cur.columns(relid) {
            if a.attgenerated == b'v' && !a.attisdropped && tab.cur.att_not_null_valid(a) {
                let mut e = var(1, a.attnum, a.atttypid, a.atttypmod, a.attcollation);
                crate::generated::expand_in_expr(&tab.cur, relid, &mut e);
                subst_new_values(&mut e, tab, a.attnum);
                virt_nn.push((a.attname.clone(), tlist.len()));
                tlist.push(e);
            }
        }
        let rows = scan_table(tab.old, ctx, relid, tlist)?;
        if let Some((name, _)) =
            (virt_nn.iter()).find(|(_, i)| rows.iter().any(|r| r[*i].is_none()))
        {
            return Err(null_values(&tab.cur, relid, name, &tab.relname));
        }
        x.notice(report!(
            Debug1,
            sqlstate::SUCCESSFUL_COMPLETION,
            "rewriting table \"%s\"",
            &tab.relname
        ));
        let (st, next) = tab.cur.rewrite_table(x, relid)?;
        tab.cur = next;
        let desc = tab.cur.tuple_desc(relid);
        let atts = tab.cur.columns(relid).to_vec();
        // a rewrite doesn't check NOT VALID not-null constraints
        let valid_nn: Vec<i16> = (atts.iter())
            .filter(|a| tab.cur.att_not_null_valid(a) && !a.attisdropped && a.attgenerated != b'v')
            .map(|a| a.attnum)
            .collect();
        if let Some(rel) = tab.cur.rel(relid) {
            crate::exec::modify::note_fillfactor(x, st.new, rel);
            tab.cur.open_toast(x, st.new, relid)?;
        }
        // under logical decoding, the rows go in while relrewrite marks the
        // table, as they would to stock's transient heap
        let logical = x.cluster().slots.logical_info_active();
        if logical {
            x.command_counter_increment()?;
            tab.cur = tab.cur.set_relrewrite(x, relid, relid)?;
            x.command_counter_increment()?;
        }
        // ATRewriteTable: TABLE_INSERT_SKIP_FSM with a BulkInsertState
        let mut bi = heapam::BulkInsert::new(true);
        for r in rows {
            let vals: Vec<Option<Datum>> =
                slots.iter().map(|s| s.and_then(|i| r[i].clone())).collect();
            for (a, v) in atts.iter().zip(&vals) {
                if valid_nn.contains(&a.attnum) && v.is_none() {
                    return Err(null_values(&tab.cur, relid, &a.attname, &tab.relname));
                }
            }
            heapam::insert_bulk(x, st.new, &desc, &vals, &mut bi)?;
        }
        if logical {
            x.command_counter_increment()?;
            tab.cur = tab.cur.set_relrewrite(x, relid, 0)?;
        }
        note_new_files(ctx, relid)?;
        // finish_heap_swap's reindex_relation: every index, the ones made
        // by this command included (they were left unbuilt).
        x.command_counter_increment()?;
        let mut ixs: Vec<Oid> = (tab.cur.indexes_of(relid)).map(|i| i.indexrelid).collect();
        ixs.sort_unstable();
        for ix in ixs {
            let next = tab.cur.reindex_new_file(x, ix, None)?;
            x.command_counter_increment()?;
            tab.cur = crate::indexcmds::build_index(ctx, &next, ix, true, false)?;
        }
    } else if tab.verify_not_null {
        x.notice(report!(
            Debug1,
            sqlstate::SUCCESSFUL_COMPLETION,
            "verifying table \"%s\"",
            &tab.relname
        ));
        let cols: Vec<_> = (tab.cur.columns(relid).iter())
            .filter(|a| tab.cur.att_not_null_valid(a) && !a.attisdropped)
            .cloned()
            .collect();
        let tlist = cols
            .iter()
            .map(|a| {
                let mut e = var(1, a.attnum, a.atttypid, a.atttypmod, a.attcollation);
                crate::generated::expand_in_expr(&tab.cur, relid, &mut e);
                e
            })
            .collect();
        for r in scan_table(&tab.cur, ctx, relid, tlist)? {
            if let Some(i) = r.iter().position(|v| v.is_none()) {
                return Err(null_values(&tab.cur, relid, &cols[i].attname, &tab.relname));
            }
        }
    }
    if let Some(spc) = tab.new_tablespace {
        x.command_counter_increment()?;
        altertable::set_tablespace(ctx, tab, spc)?;
    }
    // SET LOGGED / UNLOGGED: the owned sequences follow (SequenceChangePersistence)
    if tab.rewrite_reason & 1 != 0
        && let Some(to) = tab.cur.rel(relid).map(|r| r.relpersistence)
    {
        for (seq, _) in tab.cur.owned_sequences(x, relid, 0)? {
            if tab.cur.rel(seq).is_some_and(|r| r.relpersistence != to) {
                x.command_counter_increment()?;
                tab.cur = tab.cur.set_sequence_persistence(x, seq, to)?;
            }
        }
    }
    verify_new_checks(ctx, tab)?;
    verify_new_fks(ctx, tab)
}

/// Foreign keys are checked in a final pass (of `tab` or its partitions).
fn verify_new_fks(ctx: &QueryCtx, tab: &Altered) -> Result<()> {
    for &con in &tab.verify_fks {
        ctx.xact.command_counter_increment()?;
        crate::fkeys::validate(ctx, &tab.cur, con)?;
    }
    Ok(())
}

/// A stored generated column's expression reads the new row: a column
/// that is added or changed in the same command is replaced by its new
/// value (`own`: the generated column itself).
fn subst_new_values(e: &mut Expr, tab: &Altered, own: i16) {
    if let Expr::Var(v) = e
        && v.varno == 1
        && v.varattno != own
        && !tab.gen_attnums.contains(&v.varattno)
    {
        if let Some((_, n)) = tab.newvals.iter().rev().find(|n| n.0 == v.varattno) {
            *e = n.clone();
        } else if tab
            .old
            .attribute(tab.relid, v.varattno)
            .is_none_or(|a| a.attisdropped)
        {
            // a column added without a default
            *e = crate::analyze::null_const(v.vartype);
        }
        return;
    }
    for c in e.children_mut() {
        subst_new_values(c, tab, own);
    }
}

/// The phase 3 NOT NULL failure, with `errtablecol`.
fn null_values(cat: &CatalogSnapshot, relid: Oid, col: &str, rel: &str) -> PgError {
    let mut e = error!(
        sqlstate::NOT_NULL_VIOLATION,
        "column \"%s\" of relation \"%s\" contains null values", col, rel
    );
    e.schema = (cat.rel(relid))
        .and_then(|r| cat.namespace(r.relnamespace))
        .map(|n| n.nspname.clone());
    e.table = Some(rel.to_string());
    e.column = Some(col.to_string());
    e
}

/// No row of `relid` has a null `attnum` (a partitioned or foreign table
/// has no rows of its own).
pub(crate) fn verify_column_not_null(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    attnum: i16,
) -> Result<()> {
    let Some(rel) = cat.rel(relid).filter(|r| !matches!(r.relkind, b'p' | b'f')) else {
        return Ok(());
    };
    let a = cat.attribute(relid, attnum).unwrap();
    let mut e = var(1, a.attnum, a.atttypid, a.atttypmod, a.attcollation);
    crate::generated::expand_in_expr(cat, relid, &mut e);
    if scan_table(cat, ctx, relid, vec![e])?
        .iter()
        .any(|r| r[0].is_none())
    {
        return Err(null_values(cat, relid, &a.attname, &rel.relname));
    }
    Ok(())
}

// matches catalog/pg_constraint.c AdjustNotNullInheritance
pub(crate) fn incompatible_not_valid(con: &str, rel: &str) -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "incompatible NOT VALID constraint \"%s\" on relation \"%s\"", con, rel
    )
    .hint(
        "You might need to validate it using %s.",
        errors::args!["ALTER TABLE ... VALIDATE CONSTRAINT"],
    )
}

/// Defaults are cooked without the query text upstream
/// (`AddRelationNewConstraints`): no error position.
fn no_position(mut e: PgError) -> PgError {
    e.position = None;
    e
}

/// Remember that `relid`'s files are this transaction's.
fn note_new_files(ctx: &QueryCtx, relid: Oid) -> Result<()> {
    let xid = ctx.xact.xid()?;
    let mut v = ctx.session.new_files.borrow_mut();
    v.retain(|&(r, x)| r != relid && ctx.xact.is_current(x));
    v.push((relid, xid));
    Ok(())
}

/// The files of `relid` were made by this transaction.
fn files_are_new(ctx: &QueryCtx, relid: Oid) -> bool {
    (ctx.session.new_files.borrow().iter())
        .any(|&(r, x)| r == relid && ctx.xact.is_current_level(x))
}

pub(crate) fn note_created(ctx: &QueryCtx, relid: Oid) -> Result<()> {
    note_new_files(ctx, relid)
}

// --- RENAME, SET SCHEMA ---

/// `rename_constraint_internal` for a table's constraint (`names`: old and
/// new; `(recurse, recursing, expected_parents)`).
fn rename_constraint_rec(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    names: (&str, &str),
    (recurse, recursing, expected_parents): (bool, bool, usize),
) -> Result<CatalogSnapshot> {
    let (old, new) = names;
    let relname = cat
        .rel(relid)
        .map_or("", |r| r.relname.as_str())
        .to_string();
    let Some(con) = cat
        .constraints_of(relid)
        .find(|k| k.conname == old && k.contypid == 0)
        .cloned()
    else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "constraint \"%s\" for table \"%s\" does not exist", old, &relname
        ));
    };
    let mut cur = CatalogSnapshot::new(cat.db, cat.rows.clone());
    if con.contype == b'c' && !con.connoinherit {
        if recurse {
            for child in cat.find_all_inheritors(relid) {
                if child == relid {
                    continue;
                }
                let n = cur.inheritance_parents(child).len();
                cur = rename_constraint_rec(ctx, &cur, child, names, (false, true, n))?;
                ctx.xact.command_counter_increment()?;
            }
        } else if expected_parents == 0 && !cat.inheritance_children(relid).is_empty() {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "inherited constraint \"%s\" must be renamed in child tables too", old
            ));
        }
        if con.coninhcount as usize > expected_parents {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot rename inherited constraint \"%s\"", old
            ));
        }
    }
    let _ = recursing;
    if cur
        .constraints_of(relid)
        .any(|k| k.conname == new && k.contypid == 0)
    {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "constraint \"%s\" for relation \"%s\" already exists", new, &relname
        ));
    }
    if con.conindid != 0 && matches!(con.contype, b'p' | b'u' | b'x') {
        // the index renames its constraint too
        cur = cur.rename_relation(ctx.xact, con.conindid, new)?;
        ctx.xact.command_counter_increment()?;
    }
    if cur.constraint(con.oid).is_some_and(|k| k.conname != new) {
        cur = cur.rename_constraint(ctx.xact, con.oid, new)?;
    }
    Ok(cur)
}

pub(crate) fn rename(
    cx: &Cx,
    stmt: &ast::RenameStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let rv = stmt.relation.as_ref().unwrap();
    let cat = cx.cat;
    if stmt.rename_type == ObjectType::Tabconstraint {
        let Some(relid) = alter_target(cx, ctx, rv, stmt.missing_ok)? else {
            skip_notice(notices, &rv.relname);
            return Ok(None);
        };
        let old = stmt.subname.as_deref().unwrap_or_default();
        return Ok(Some(rename_constraint_rec(
            ctx,
            cat,
            relid,
            (old, &stmt.newname),
            (rv.inh, false, 0),
        )?));
    }
    if matches!(
        stmt.rename_type,
        ObjectType::Table
            | ObjectType::View
            | ObjectType::Matview
            | ObjectType::ForeignTable
            | ObjectType::Index
    ) {
        let Some(relid) = alter_target(cx, ctx, rv, stmt.missing_ok)? else {
            skip_notice(notices, &rv.relname);
            return Ok(None);
        };
        // RenameRelation / RenameRelationInternal: ShareUpdateExclusiveLock
        // for an index renamed by ALTER INDEX, else AccessExclusiveLock
        // (ALTER INDEX on a table takes AccessExclusiveLock too)
        let is_index = matches!(cat.rel(relid).map(|r| r.relkind), Some(b'i' | b'I'));
        let mode = if stmt.rename_type == ObjectType::Index && is_index {
            storage::lmgr::SHARE_UPDATE_EXCLUSIVE
        } else {
            storage::lmgr::ACCESS_EXCLUSIVE
        };
        crate::lockcmds::lock_rel(ctx, relid, mode)?;
        if stmt.rename_type == ObjectType::ForeignTable
            && cat.rel(relid).is_some_and(|r| r.relkind != b'f')
        {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a foreign table", &rv.relname
            ));
        }
        // RangeVarCallbackForAlterRelation
        if stmt.rename_type == ObjectType::View && cat.rel(relid).is_some_and(|r| r.relkind != b'v')
        {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a view", &rv.relname
            ));
        }
        if stmt.rename_type == ObjectType::Matview
            && cat.rel(relid).is_some_and(|r| r.relkind != b'm')
        {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a materialized view", &rv.relname
            ));
        }
        let snap = cat.rename_relation(ctx.xact, relid, &stmt.newname)?;
        // RenameRelationInternal: an index renames its constraint too
        if matches!(cat.rel(relid).map(|r| r.relkind), Some(b'i' | b'I'))
            && let Some(con) = (cat.rows.constraint.iter())
                .find(|k| k.conindid == relid && matches!(k.contype, b'p' | b'u' | b'x'))
        {
            ctx.xact.command_counter_increment()?;
            return Ok(Some(snap.rename_constraint(
                ctx.xact,
                con.oid,
                &stmt.newname,
            )?));
        }
        return Ok(Some(snap));
    }
    // renameatt
    let Some(relid) = cat.range_var_get_relid(
        cx.sp,
        rv.catalogname.as_deref(),
        rv.schemaname.as_deref(),
        &rv.relname,
        stmt.missing_ok,
    )?
    else {
        skip_notice(notices, &rv.relname);
        return Ok(None);
    };
    let rel = cat.rel(relid).unwrap();
    if !matches!(
        rel.relkind,
        b'r' | b'v' | b'm' | b'c' | b'i' | b'I' | b'f' | b'p'
    ) {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot rename columns of relation \"%s\"", &rel.relname
        )
        .detail(relkind_detail(rel.relkind), vec![]));
    }
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(not_owner(rel.relkind, &rel.relname));
    }
    if is_system_class(cat, relid) && !ctx.guc.guc().bool("allow_system_table_mods") {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &rel.relname
        ));
    }
    let old = stmt.subname.as_deref().unwrap_or_default();
    // renameatt_internal's recursion: the inheritors first, each
    // expecting the column from as many parents as it has in the set.
    let mut cur: Option<CatalogSnapshot> = None;
    if rv.inh {
        cur = rename_att_inheritors(cat, cur, ctx, relid, old, &stmt.newname)?;
    } else if !cat.inheritance_children(relid).is_empty() {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "inherited column \"%s\" must be renamed in child tables too", old
        ));
    }
    // the attributes of a composite type's typed tables
    if rel.relkind == b'c' {
        for child in typed_tables(cat, relid, stmt.behavior)? {
            // (renameatt_internal with recurse: the typed table's inheritors too)
            cur = rename_att_inheritors(cat, cur, ctx, child, old, &stmt.newname)?;
            let c = cur.as_ref().unwrap_or(cat);
            let next = rename_att(c, ctx, child, old, &stmt.newname, 0, true)?;
            ctx.xact.command_counter_increment()?;
            cur = Some(next);
        }
    }
    Ok(Some(rename_att(
        cur.as_ref().unwrap_or(cat),
        ctx,
        relid,
        old,
        &stmt.newname,
        0,
        false,
    )?))
}

/// `renameatt_internal`'s recursion: the inheritors of `relid`, each
/// expecting the column from as many parents as it has in the set.
fn rename_att_inheritors(
    cat: &CatalogSnapshot,
    mut cur: Option<CatalogSnapshot>,
    ctx: &QueryCtx,
    relid: Oid,
    old: &str,
    new: &str,
) -> Result<Option<CatalogSnapshot>> {
    let members = cur.as_ref().unwrap_or(cat).find_all_inheritors(relid);
    for &child in &members[1..] {
        let c = cur.as_ref().unwrap_or(cat);
        let parents = c.inheritance_parents(child);
        let n = parents.iter().filter(|p| members.contains(p)).count() as i16;
        let next = rename_att(c, ctx, child, old, new, n, false)?;
        ctx.xact.command_counter_increment()?;
        cur = Some(next);
    }
    Ok(cur)
}

/// `find_typed_table_dependencies`: the tables made `OF` composite type
/// `relid`; with RESTRICT, any is an error.
fn typed_tables(
    cat: &CatalogSnapshot,
    relid: Oid,
    behavior: ast::DropBehavior,
) -> Result<Vec<Oid>> {
    let rel = cat.rel(relid).unwrap();
    let out: Vec<Oid> = (cat.rows.class.iter())
        .filter(|c| c.reloftype == rel.reltype)
        .map(|c| c.oid)
        .collect();
    if !out.is_empty() && behavior == ast::DropBehavior::Restrict {
        return Err(error!(
            sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
            "cannot alter type \"%s\" because it is the type of a typed table", &rel.relname
        )
        .hint(
            "Use ALTER ... CASCADE to alter the typed tables too.",
            vec![],
        ));
    }
    Ok(out)
}

/// One table's part of `renameatt_internal`.
fn rename_att(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    old: &str,
    new: &str,
    expected_parents: i16,
    recursing: bool,
) -> Result<CatalogSnapshot> {
    let rel = cat.rel(relid).unwrap();
    if rel.reloftype != 0 && expected_parents == 0 && !recursing {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot rename column of typed table"
        ));
    }
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(not_owner(rel.relkind, &rel.relname));
    }
    let Some(a) = (cat.attributes(relid).iter()).find(|a| a.attname == old && !a.attisdropped)
    else {
        return Err(error!(
            sqlstate::UNDEFINED_COLUMN,
            "column \"%s\" does not exist", old
        ));
    };
    if a.attnum <= 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot rename system column \"%s\"", old
        ));
    }
    if a.attinhcount > expected_parents {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "cannot rename inherited column \"%s\"", old
        ));
    }
    if let Some(b) = cat.attribute_by_name(relid, new) {
        return Err(if b.attnum <= 0 {
            error!(
                sqlstate::DUPLICATE_COLUMN,
                "column name \"%s\" conflicts with a system column name", new
            )
        } else {
            error!(
                sqlstate::DUPLICATE_COLUMN,
                "column \"%s\" of relation \"%s\" already exists", new, &rel.relname
            )
        });
    }
    cat.rename_column(ctx.xact, relid, a.attnum, new)
}

pub(crate) fn set_schema(
    cx: &Cx,
    stmt: &ast::AlterObjectSchemaStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let rv = stmt.relation.as_ref().unwrap();
    let Some(relid) = alter_target(cx, ctx, rv, stmt.missing_ok)? else {
        skip_notice(notices, &rv.relname);
        return Ok(None);
    };
    let rel = cx.cat.rel(relid).unwrap().clone();
    if stmt.object_type == ObjectType::ForeignTable && rel.relkind != b'f' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a foreign table", &rv.relname
        ));
    }
    if stmt.object_type == ObjectType::Matview && rel.relkind != b'm' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a materialized view", &rv.relname
        ));
    }
    if rel.relkind == b't' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot change schema of TOAST table \"%s\"", &rel.relname
        )
        .hint("Change the schema of the table instead.", vec![]));
    }
    let newrv = ast::RangeVar {
        catalogname: None,
        schemaname: Some(stmt.newschema.clone()),
        relname: rel.relname.clone(),
        inh: true,
        relpersistence: b'p',
        alias: None,
        location: -1,
    };
    let mut made = None;
    let nsp = crate::utility::creation_namespace_only(cx, ctx, &newrv, &mut made)?;
    let cat = made.as_ref().unwrap_or(cx.cat);
    let old = rel.relnamespace;
    // CheckSetNamespace
    if cat.temp_backend(nsp).is_some() || cat.temp_backend(old).is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move objects into or out of temporary schemas"
        ));
    }
    if nsp == PG_TOAST_NAMESPACE || old == PG_TOAST_NAMESPACE {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move objects into or out of TOAST schema"
        ));
    }
    if nsp == old {
        return Ok(made);
    }
    Ok(Some(cat.set_namespace(ctx.xact, relid, nsp)?))
}

// --- TRUNCATE ---

/// `heap_truncate_find_FKs`: the tables with foreign keys to `of` that
/// aren't in `of`, by OID.
/// A partition's copy stands for its topmost constraint: the tables
/// referencing that one's table count too.
// matches src/backend/catalog/heap.c heap_truncate_find_FKs
fn heap_truncate_find_fks(cat: &CatalogSnapshot, of: &[Oid]) -> Vec<Oid> {
    let mut oids = of.to_vec();
    loop {
        let mut v = Vec::new();
        let mut parents: Vec<Oid> = Vec::new();
        for c in (cat.rows.constraint.iter())
            .filter(|c| c.contype == b'f' && oids.contains(&c.confrelid))
        {
            if c.conparentid != 0 && !parents.contains(&c.conparentid) {
                parents.push(c.conparentid);
            }
            if !of.contains(&c.conrelid) {
                v.push(c.conrelid);
            }
        }
        let mut restart = false;
        let mut i = 0;
        while i < parents.len() {
            if let Some(p) = cat.constraint(parents[i]) {
                if p.conparentid != 0 {
                    if !parents.contains(&p.conparentid) {
                        parents.push(p.conparentid);
                    }
                } else if !oids.contains(&p.confrelid) {
                    oids.push(p.confrelid);
                    restart = true;
                }
            }
            i += 1;
        }
        if !restart {
            v.sort_unstable();
            v.dedup();
            return v;
        }
    }
}

/// `heap_truncate_check_FKs`: no table outside `relids` may have a
/// foreign key to one in it (`temp`: for ON COMMIT DELETE ROWS).
// matches src/backend/catalog/heap.c heap_truncate_check_FKs
pub(crate) fn heap_truncate_check_fks(
    cat: &CatalogSnapshot,
    relids: &[Oid],
    temp: bool,
) -> Result<()> {
    let oids: Vec<Oid> = (relids.iter().copied())
        .filter(|&r| {
            cat.rel(r)
                .is_some_and(|r| r.relhastriggers || r.relkind == b'p')
        })
        .collect();
    for &relid in &oids {
        if let Some(&other) = heap_truncate_find_fks(cat, &[relid])
            .iter()
            .find(|o| !oids.contains(o))
        {
            let name = |r: Oid| cat.rel(r).map_or(String::new(), |r| r.relname.clone());
            if temp {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "unsupported ON COMMIT and foreign key combination"
                )
                .detail(
                    "Table \"%s\" references \"%s\", but they do not have the same ON COMMIT setting.",
                    errors::args![name(other), name(relid)],
                ));
            }
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot truncate a table referenced in a foreign key constraint"
            )
            .detail(
                "Table \"%s\" references \"%s\".",
                errors::args![name(other), name(relid)],
            )
            .hint(
                "Truncate table \"%s\" at the same time, or use TRUNCATE ... CASCADE.",
                errors::args![name(other)],
            ));
        }
    }
    Ok(())
}

pub(crate) fn truncate(
    cx: &Cx,
    stmt: &ast::TruncateStmt,
    ctx: &QueryCtx,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut relids: Vec<Oid> = Vec::new();
    // truncate_check_rel, truncate_check_perms, truncate_check_activity
    // (inheritance children skip truncate_check_perms: ExecuteTruncate)
    let check = |relid: Oid, perms: bool| -> Result<()> {
        let rel = cat.rel(relid).unwrap();
        if !matches!(rel.relkind, b'r' | b'p' | b'f') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot truncate relation \"%s\"", &rel.relname
            )
            .detail(relkind_detail(rel.relkind), vec![]));
        }
        if rel.relkind == b'f' {
            crate::fdw::check_restricted(&crate::copy::bare_cx(ctx), relid)?;
            crate::fdw::truncate_check(cat, relid)?;
        }
        if perms {
            crate::aclchk::check_rel(ctx, relid, catalog::ACL_TRUNCATE)?;
        }
        // pg_upgrade sets pg_largeobject's and pg_largeobject_metadata's
        // relfilenumbers by truncating them
        if is_system_class(cat, relid)
            && !ctx.guc.guc().bool("allow_system_table_mods")
            && (ctx.xact.binary_upgrade().is_none()
                || !matches!(
                    relid,
                    catalog::PG_LARGEOBJECT | catalog::PG_LARGEOBJECT_METADATA
                ))
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied: \"%s\" is a system catalog", &rel.relname
            ));
        }
        if others_temp(cat, ctx, relid) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot truncate temporary tables of other sessions"
            ));
        }
        Ok(())
    };
    for rv in &stmt.relations {
        let relid = cat
            .range_var_get_relid(
                cx.sp,
                rv.catalogname.as_deref(),
                rv.schemaname.as_deref(),
                &rv.relname,
                false,
            )?
            .unwrap();
        // ExecuteTruncate: the inheritance children too, unless ONLY.
        let root = relid;
        if !rv.inh && cat.rel(relid).is_some_and(|r| r.relkind == b'p') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "cannot truncate only a partitioned table"
            )
            .hint(
                "Do not specify the ONLY keyword, or use TRUNCATE ONLY on the partitions directly.",
                vec![],
            ));
        }
        let members = match rv.inh {
            true => cat.find_all_inheritors(relid),
            false => vec![relid],
        };
        for relid in members {
            if relids.contains(&relid) {
                continue;
            }
            if relid != root && others_temp(cat, ctx, relid) {
                continue;
            }
            check(relid, relid == root)?;
            crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
            crate::trigger::check_not_in_use(ctx, relid, "TRUNCATE")?;
            relids.push(relid);
        }
    }
    if stmt.behavior == ast::DropBehavior::Cascade {
        loop {
            let more = heap_truncate_find_fks(cat, &relids);
            if more.is_empty() {
                break;
            }
            for relid in more {
                // (sent at once: a permission error on the table follows)
                ctx.session.notices.borrow_mut().push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "truncate cascades to table \"%s\"",
                    cat.rel(relid).map_or("", |r| r.relname.as_str())
                ));
                check(relid, true)?;
                relids.push(relid);
            }
        }
    } else {
        heap_truncate_check_fks(cat, &relids, false)?;
    }
    // RESTART IDENTITY: the owned sequences, which we must own
    let mut seqs = Vec::new();
    if stmt.restart_seqs {
        for &relid in &relids {
            for (seq, _) in cat.owned_sequences(ctx.xact, relid, 0)? {
                crate::seqcmds::own_sequence(cx, ctx, seq)?;
                if !seqs.contains(&seq) {
                    seqs.push(seq);
                }
            }
        }
    }
    // ExecBSTruncateTriggers, all before any truncation
    use crate::trigger::{AfterQueue, RelTriggers, TRUNCATE};
    let mut trigs = Vec::new();
    {
        let ecx = crate::copy::bare_cx(ctx);
        for &relid in &relids {
            if let Some(rt) = RelTriggers::load(&ecx, relid)? {
                rt.before_statement(&ecx, TRUNCATE, None)?;
                trigs.push(rt);
            }
        }
    }
    let mut cur = copy(cat);
    // RelationIsLogicallyLogged: permanent tables (partitioned ones too,
    // a root published via_root is truncated by its own id), not catalogs
    let logged: Vec<Oid> = (relids.iter().copied())
        .filter(|&r| {
            cur.rel(r).is_some_and(|c| {
                matches!(c.relkind, b'r' | b'p')
                    && c.relpersistence == b'p'
                    && r >= storage::xact::FIRST_NORMAL_OBJECT_ID
            })
        })
        .collect();
    // foreign tables, per server (ExecuteTruncateGuts' ft_htab)
    let mut foreign: Vec<(Oid, Vec<Oid>)> = Vec::new();
    for relid in relids {
        // ExecuteTruncateGuts: partitioned tables have no storage.
        if cur.rel(relid).is_some_and(|r| r.relkind == b'p') {
            continue;
        }
        if cur.rel(relid).is_some_and(|r| r.relkind == b'f') {
            let srv = cur.foreign_table(relid).map_or(0, |f| f.ftserver);
            match foreign.iter_mut().find(|(s, _)| *s == srv) {
                Some((_, v)) => v.push(relid),
                None => foreign.push((srv, vec![relid])),
            }
            continue;
        }
        // pgstat_count_truncate
        (ctx.session.stats.borrow_mut()).count_truncate(relid, ctx.xact.nest_level() + 1);
        if files_are_new(ctx, relid) {
            cur.truncate_in_place(ctx.xact, relid)?;
            crate::extam::truncate(&cur, ctx.xact, relid)?;
        } else {
            let loc = cur.locator(ctx.xact.cluster(), relid)?;
            storage::predicate::check_table_conflict_in(ctx.xact, &loc)?;
            cur = cur.truncate_new_files(ctx.xact, relid)?;
            crate::extam::truncate(&cur, ctx.xact, relid)?;
            note_new_files(ctx, relid)?;
        }
        ctx.xact.command_counter_increment()?;
    }
    for (_, rels) in &foreign {
        let ecx = crate::copy::bare_cx(ctx);
        let routine = crate::fdw::routine_by_relid(&cur, rels[0])?;
        routine.exec_truncate(
            &ecx,
            rels,
            stmt.behavior == ast::DropBehavior::Cascade,
            stmt.restart_seqs,
        )?;
    }
    for seq in seqs {
        cur = crate::seqcmds::reset_sequence(&cur, ctx, seq)?;
    }
    storage::logical::log_truncate(
        ctx.xact,
        &logged,
        stmt.behavior == ast::DropBehavior::Cascade,
        stmt.restart_seqs,
    )?;
    // ExecASTruncateTriggers and AfterTriggerEndQuery, over the
    // truncated tables (procedural code reads the session's catalogs).
    if !trigs.is_empty() {
        *ctx.session.catalog.borrow_mut() = Some(std::sync::Arc::new(copy(&cur)));
        let mut ecx = crate::copy::bare_cx(ctx);
        ecx.io.cat = &cur;
        let mut after = AfterQueue::default();
        for rt in &trigs {
            after.add(&ecx, rt, 0, TRUNCATE, None, None, None, (None, None))?;
        }
        after.fire(&ecx)?;
    }
    Ok(Some(cur))
}

// --- CREATE TABLE AS / SELECT INTO ---

/// The query and INTO clause of `SELECT ... INTO` (the leftmost SELECT of
/// a set operation holds it), if `stmt` is one.
pub(crate) fn select_into(stmt: &Stmt) -> Option<&ast::IntoClause> {
    let Stmt::Select(s) = stmt else { return None };
    leftmost_into(s)
}

/// The INTO clause of `s`'s leftmost SELECT.
pub(crate) fn leftmost_into(mut s: &ast::SelectStmt) -> Option<&ast::IntoClause> {
    while let Some(l) = s
        .larg
        .as_deref()
        .filter(|_| s.op != ast::SetOperation::None)
    {
        s = l;
    }
    s.into_clause.as_deref()
}

/// `stmt` without its INTO clause.
pub(crate) fn strip_into(stmt: &Stmt) -> Stmt {
    let Stmt::Select(s) = stmt else {
        unreachable!()
    };
    let mut s = s.clone();
    fn strip(s: &mut ast::SelectStmt) {
        s.into_clause = None;
        if s.op != ast::SetOperation::None
            && let Some(l) = s.larg.as_deref_mut()
        {
            strip(l);
        }
    }
    strip(&mut s);
    Stmt::Select(s)
}

/// `CreateTableAsRelExists`'s lookup.
pub(crate) fn ctas_exists(cx: &Cx, ctx: &QueryCtx, rv: &ast::RangeVar) -> Result<bool> {
    let mut made = None;
    let (nsp, _) = creation_namespace(cx, ctx, rv, &mut made)?;
    Ok(made
        .as_ref()
        .unwrap_or(cx.cat)
        .rel_by_name(&rv.relname, nsp)
        .is_some())
}

/// `ExecCreateTableAs`. Returns the tag and the new catalogs.
pub(crate) fn create_table_as(
    cx: &Cx,
    query: &Stmt,
    into: &ast::IntoClause,
    if_not_exists: bool,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    bound: Vec<Option<types::Datum>>,
) -> Result<(String, Option<CatalogSnapshot>)> {
    // CREATE TABLE AS EXECUTE: the prepared statement's plan, run below
    let mut executed = None;
    // the statement as the executor hooks see it: the prepared one's, or
    // the whole string's query (ExecCreateTableAs' JumbleQuery)
    let mut hook_stmt = (cx.sql.into(), (0, 0), 0, None);
    let query = if let Stmt::Execute(e) = query {
        let (p, vals) = crate::preparecmds::plan_execute(cx.sql, e, ctx)?;
        executed = Some((p.plan.clone(), vals));
        hook_stmt = (p.source.clone(), p.stmt_span, p.query_id, p.generic.get());
        (*p.query).clone()
    } else {
        let mut q = analyze_query(cx, query)?;
        hook_stmt.2 = crate::modules::analyzed(&crate::io_cx(ctx), cx.sql, (0, 0), &q)?;
        crate::aclchk::mark(cx.cat, &mut q, Some(query));
        // parserOpenTable's locks
        crate::lockcmds::lock_query(ctx, &q, Some(cx))?;
        let rls = crate::rowsecurity::RlsEnv::of(ctx.guc, ctx.role);
        crate::rewrite::rewrite(cx.cat, cx.sp, cx.dt, Some(rls), &mut q)?;
        // AcquireRewriteLocks
        crate::lockcmds::lock_query(ctx, &q, None)?;
        q
    };
    // CreateTableAsRelExists
    let mut made = None;
    let rv = &into.rel;
    let (nsp, persistence) = creation_namespace(cx, ctx, rv, &mut made)?;
    let cat = made.as_ref().unwrap_or(cx.cat);
    if let Some(r) = cat.rel_by_name(&rv.relname, nsp) {
        if !if_not_exists {
            return Err(error!(
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists", &rv.relname
            ));
        }
        crate::extension::check_membership_in_current_extension(cx, ctx, (1259, r.oid, 0))?;
        notices.push(report!(
            Notice,
            sqlstate::DUPLICATE_TABLE,
            "relation \"%s\" already exists, skipping",
            &rv.relname
        ));
        return Ok(("CREATE TABLE AS".into(), made));
    }
    let plan = if into.skip_data {
        None
    } else if let Some((pl, _)) = &executed {
        Some(pl.clone())
    } else {
        let start = std::time::Instant::now();
        let nest = ctx.session.nest();
        let plan =
            crate::ri_triggers::plan_in_session(cx.cat, crate::copy::bare_cx(ctx).io.env, &query)?;
        drop(nest);
        let (_, span, query_id, _) = hook_stmt;
        crate::modules::planned(&crate::io_cx(ctx), cx.sql, span, query_id, start.elapsed())?;
        Some(plan)
    };
    // intorel_startup: the columns from the target list.
    let mut names = into.col_names.iter();
    let mut columns = Vec::new();
    let tms = crate::plan::query_plan_typmods(&query);
    for (i, t) in query.target_list.iter().filter(|t| !t.resjunk).enumerate() {
        let name = names
            .next()
            .cloned()
            .unwrap_or_else(|| t.resname.clone().unwrap_or_default());
        let typid = t.expr.typ();
        let coll = t.expr.collation();
        if coll == 0 && cat.typ(typid).is_some_and(|ty| ty.typcollation != 0) {
            return Err(error!(
                sqlstate::INDETERMINATE_COLLATION,
                "no collation was derived for column \"%s\" with collatable type %s",
                &name,
                cx.format_type(typid)
            )
            .hint(
                "Use the COLLATE clause to set the collation explicitly.",
                vec![],
            ));
        }
        columns.push(ColumnDef {
            name,
            typid,
            typmod: tms.get(i).copied().unwrap_or_else(|| t.expr.typmod()),
            ndims: 0,
            collation: Some(coll),
            not_null: false,
            not_null_name: None,
            default: None,
            default_deps: Vec::new(),
            generated: 0,
            inhcount: 0,
            is_local: true,
            compression: 0,
            storage: 0,
            storage_clause: 0,
        });
    }
    if names.next().is_some() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "too many column names were specified"
        ));
    }
    // BuildDescForRelation: USAGE on every column's type
    for c in &columns {
        crate::aclchk::check_type_usage(ctx, cat, c.typid)?;
    }
    let def = CreateTable {
        name: rv.relname.clone(),
        namespace: nsp,
        owner: ctx.role,
        columns,
        persistence,
        options: crate::utility::reloptions_create(&into.options)?,
        toast_options: crate::utility::toast_reloptions(&[], &into.options, false)?,
        tablespace: crate::utility::relation_tablespace(
            cx,
            ctx,
            into.table_space_name.as_deref(),
            persistence,
        )?,
        parents: Vec::new(),
        inherited_not_nulls: Vec::new(),
        reserved_constraint_names: Vec::new(),
        kind: b'r',
        am: crate::utility::relation_am(cat, ctx, into.access_method.as_deref(), b'r', None)?,
        allow_anyarray: ctx.guc.guc().bool("allow_system_table_mods"),
    };
    crate::utility::check_on_commit(into.on_commit, persistence)?;
    let (relid, snap) = cat.create_table(ctx.xact, &def)?;
    crate::utility::register_on_commit(ctx, relid, into.on_commit)?;
    note_created(ctx, relid)?;
    ctx.xact.command_counter_increment()?;
    let Some(plan) = plan else {
        // (ExecuteQuery reports the empty scan of its portal)
        let tag = if executed.is_some() {
            "SELECT 0"
        } else {
            "CREATE TABLE AS"
        };
        return Ok((tag.into(), Some(snap)));
    };
    let (source, span, query_id, generic) = hook_stmt;
    let p = Prepared::bare(query, plan, source, span, query_id);
    p.generic.set(generic);
    crate::aclchk::check(ctx, &p.perms)?;
    let vals = executed.map_or(bound, |(_, v)| v);
    let watch = crate::modules::executor_start(ctx, &p, &vals)?;
    let mut ecx = crate::exec_cx(&p, ctx);
    ecx.ext_params = vals.clone();
    let mut rows = Vec::new();
    crate::run_datums(&ecx, &p, false, &mut |r| {
        rows.push(r);
        Ok(())
    })?;
    if let Some(w) = watch {
        crate::modules::executor_end(ctx, &p, &vals, w, None, rows.len() as u64)?;
    }
    let desc = snap.tuple_desc(relid);
    let loc = snap.locator(ctx.xact.cluster(), relid)?;
    let n = desc.len();
    if let Some(rel) = snap.rel(relid) {
        crate::exec::modify::note_fillfactor(ctx.xact, loc, rel);
        snap.open_toast(ctx.xact, loc, relid)?;
    }
    // createas.c: TABLE_INSERT_SKIP_FSM with a BulkInsertState
    let mut bi = heapam::BulkInsert::new(true);
    for mut r in rows.iter().cloned() {
        r.truncate(n);
        heapam::insert_bulk(ctx.xact, loc, &desc, &r, &mut bi)?;
    }
    Ok((format!("SELECT {}", rows.len()), Some(snap)))
}

fn analyze_query(cx: &Cx, stmt: &Stmt) -> Result<crate::nodes::Query> {
    crate::analyze::analyze(cx, stmt)
}

/// Analyze the query of CREATE TABLE AS / SELECT INTO (others: nothing).
/// The query of CREATE TABLE AS or SELECT INTO, analyzed (for its
/// locks); `None` for other statements.
pub(crate) fn analyze_ctas(cx: &Cx, stmt: &Stmt) -> Result<Option<crate::nodes::Query>> {
    match stmt {
        Stmt::CreateTableAs(c) if matches!(*c.query, Stmt::Execute(_)) => Ok(None),
        Stmt::CreateTableAs(c) if c.objtype == ObjectType::Matview => {
            crate::matview::transform(cx, c).map(|_| None)
        }
        Stmt::CreateTableAs(c) => analyze_query(cx, &c.query).map(Some),
        Stmt::Select(_) => analyze_query(cx, &strip_into(stmt)).map(Some),
        _ => Ok(None),
    }
}

pub(crate) fn ctas(
    cx: &Cx,
    stmt: &Stmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    bound: Vec<Option<types::Datum>>,
) -> Result<(String, Option<CatalogSnapshot>)> {
    match stmt {
        Stmt::CreateTableAs(c) => {
            create_table_as(cx, &c.query, &c.into, c.if_not_exists, ctx, notices, bound)
        }
        _ => {
            let into = select_into(stmt).unwrap().clone();
            create_table_as(cx, &strip_into(stmt), &into, false, ctx, notices, bound)
        }
    }
}

// --- ON COMMIT and session end ---

/// `PreCommit_on_commit_actions`: empty the ON COMMIT DELETE ROWS tables,
/// drop the ON COMMIT DROP ones. Returns the new catalogs if any were
/// dropped.
pub fn pre_commit(ctx: &QueryCtx) -> Result<Option<CatalogSnapshot>> {
    let x = ctx.xact;
    // AfterTriggerFireDeferred comes first.
    crate::trigger::fire_deferred(&crate::copy::bare_cx(ctx), true)?;
    crate::portalcmds::pre_commit(ctx)?;
    let items: Vec<OnCommit> = {
        let mut v = ctx.session.on_commit.borrow_mut();
        v.retain(|i| crate::xid_stands(x, i.xid) && ctx.catalog.rel(i.relid).is_some());
        v.clone()
    };
    // matches src/backend/commands/tablecmds.c PreCommit_on_commit_actions:
    // latest registration first; truncate everything (heap_truncate), then
    // drop the ON COMMIT DROP tables together, cascading quietly.
    // ON COMMIT DELETE ROWS tables are still empty if the transaction
    // used no temp objects.
    let truncate: Vec<Oid> = items
        .iter()
        .rev()
        .filter(|i| !i.drop && x.accessed_temp())
        .map(|i| i.relid)
        .collect();
    let drop: Vec<_> = (items.iter().rev())
        .filter(|i| i.drop)
        .map(|i| (1259, i.relid, 0))
        .collect();
    if !truncate.is_empty() {
        for &relid in &truncate {
            crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        }
        heap_truncate_check_fks(ctx.catalog, &truncate, true)?;
        for &relid in &truncate {
            ctx.catalog.truncate_in_place(x, relid)?;
            crate::extam::truncate(ctx.catalog, x, relid)?;
        }
        x.command_counter_increment()?;
    }
    if drop.is_empty() {
        return Ok(None);
    }
    let cx = crate::preparecmds::cx(ctx, "");
    let cat = crate::typecmds::perform_deletion(&cx, ctx, &drop, true, &mut Vec::new())?;
    ctx.session.on_commit.borrow_mut().retain(|i| !i.drop);
    Ok(Some(cat))
}

/// `RemoveTempRelations` at session end: drop the session's temp tables.
pub fn remove_temp_relations(ctx: &QueryCtx) -> Result<Option<CatalogSnapshot>> {
    match ctx.session.temp_namespace(ctx.xact) {
        Some(nsp) => {
            let cat = ctx.catalog.drop_relations_in(ctx.xact, nsp)?;
            Ok(Some(match ctx.session.temp.get() {
                Some(t) => cat.drop_relations_in(ctx.xact, t.toast)?,
                None => cat,
            }))
        }
        None => Ok(None),
    }
}

/// `ATPrepAddPrimaryKey`: does PRIMARY KEY column `col` need a NOT NULL
/// constraint queued (none yet)? Checks the one there, and with ONLY that
/// every child has one.
fn pk_needs_not_null(cat: &CatalogSnapshot, relid: Oid, col: &str, recurse: bool) -> Result<bool> {
    // matches commands/tablecmds.c verifyNotNullPKCompatible
    let verify = |c: &catalog::PgConstraint| {
        let bad = if c.connoinherit {
            Some((
                "NO INHERIT",
                "You might need to make the existing constraint inheritable using %s.",
                "ALTER TABLE ... ALTER CONSTRAINT ... INHERIT",
            ))
        } else if !c.convalidated {
            Some((
                "NOT VALID",
                "You might need to validate it using %s.",
                "ALTER TABLE ... VALIDATE CONSTRAINT",
            ))
        } else {
            None
        };
        match bad {
            Some((what, hint, cmd)) => Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot create primary key on column \"%s\"", col
            )
            .detail(
                "The constraint \"%s\" on column \"%s\" of table \"%s\", marked %s, is incompatible with a primary key.",
                errors::args![
                    &c.conname,
                    col,
                    cat.rel(c.conrelid).map_or("", |r| r.relname.as_str()),
                    what
                ],
            )
            .hint(hint, errors::args![cmd])),
            None => Ok(()),
        }
    };
    let nn = |rel: Oid| {
        cat.attribute_by_name(rel, col)
            .and_then(|a| cat.not_null_constraint(rel, a.attnum))
    };
    if let Some(c) = nn(relid) {
        verify(c)?;
        return Ok(false);
    }
    if !recurse {
        for child in cat.inheritance_children(relid) {
            match nn(child) {
                Some(c) => verify(c)?,
                None => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "column \"%s\" of table \"%s\" is not marked NOT NULL",
                        col,
                        cat.rel(child).map_or("", |r| r.relname.as_str())
                    ));
                }
            }
        }
    }
    Ok(true)
}

/// The child's part of a NOT NULL constraint `name` on `col`: SET NOT NULL
/// (`set`, ATExecSetNotNull recursing) or ADD CONSTRAINT.
pub(crate) fn not_null_cmd(name: &str, col: &str, set: bool) -> ast::AlterTableCmd {
    ast::AlterTableCmd {
        subtype: if set {
            ast::AlterTableType::SetNotNull
        } else {
            ast::AlterTableType::AddConstraint
        },
        name: set.then(|| col.to_string()),
        def: Some(Node::Constraint(Box::new(ast::Constraint {
            contype: ConstrType::NotNull,
            conname: Some(name.to_string()),
            keys: vec![col.to_string()],
            initially_valid: true,
            ..Default::default()
        }))),
        ..Default::default()
    }
}
