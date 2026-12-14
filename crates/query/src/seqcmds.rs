//! CREATE SEQUENCE, ALTER SEQUENCE and DROP SEQUENCE (src/backend/commands/
//! sequence.c `DefineSequence`, `AlterSequence`, `init_params`,
//! `process_owned_by`; tablecmds.c `RemoveRelations` for sequences).
//! `serial` and identity columns are in the [`serial`] part below.
//!
//! The catalog rows and the sequence page are written by
//! `catalog::sequence` and `storage::sequence`.
//!
//! Not here: ALTER SEQUENCE ... SET LOGGED/UNLOGGED, default privileges.

use crate::QueryCtx;
use crate::analyze::{Cx, ParseState};
use crate::utility::{UtilityResult, creation_namespace};
use catalog::{CatalogSnapshot, NewSequence, SeqForm};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, DefElem, DropBehavior, Node, ObjectType, Stmt};
use storage::Oid;
use storage::sequence::SeqData;
use types::typoid::{INT2, INT4, INT8};

const PG_CLASS: Oid = 1259;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateSeq(_) | Stmt::AlterSeq(_) => true,
        Stmt::Discard(d) => d.target == ast::DiscardMode::Sequences,
        Stmt::AlterTable(a) => match a.objtype {
            ObjectType::Sequence => true,
            ObjectType::Table | ObjectType::ForeignTable => a.cmds.iter().any(identity_cmd),
            _ => false,
        },
        Stmt::Rename(r) => r.rename_type == ObjectType::Sequence,
        Stmt::AlterObjectSchema(a) => a.object_type == ObjectType::Sequence,
        Stmt::Drop(d) => d.remove_type == ObjectType::Sequence,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateSeq(_) => "CREATE SEQUENCE",
        Stmt::AlterSeq(_) => "ALTER SEQUENCE",
        Stmt::Discard(_) => "DISCARD SEQUENCES",
        Stmt::AlterTable(a) if a.objtype == ObjectType::Table => "ALTER TABLE",
        Stmt::AlterTable(a) if a.objtype == ObjectType::ForeignTable => "ALTER FOREIGN TABLE",
        Stmt::AlterTable(_) | Stmt::Rename(_) | Stmt::AlterObjectSchema(_) => "ALTER SEQUENCE",
        _ => "DROP SEQUENCE",
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if let Stmt::Discard(_) = stmt {
        // ResetSequenceCaches
        ctx.session.seqs.take();
        return Ok(UtilityResult {
            tag: tag(stmt).into(),
            catalog: None,
            notices: Vec::new(),
            rows: None,
        });
    }
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
        ));
    }
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::CreateSeq(s) => create_sequence(&cx, ctx, s, &mut notices)?.1,
        Stmt::AlterSeq(s) => alter_sequence(&cx, ctx, s, &mut notices)?,
        Stmt::Drop(d) => drop_sequences(&cx, ctx, d, &mut notices)?,
        Stmt::AlterTable(a)
            if matches!(a.objtype, ObjectType::Table | ObjectType::ForeignTable) =>
        {
            alter_table_identity(&cx, a, ctx, &mut notices)?
        }
        Stmt::AlterTable(a) => alter_sequence_cmds(&cx, a, ctx, &mut notices)?,
        Stmt::Rename(r) => rename_sequence(&cx, r, ctx, &mut notices)?,
        Stmt::AlterObjectSchema(a) => set_schema_sequence(&cx, a, ctx, &mut notices)?,
        _ => unreachable!(),
    };
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

fn conflicting(cx: &Cx, d: &DefElem) -> PgError {
    cx.pos(
        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
        d.location,
    )
}

/// `defGetInt64`.
fn def_get_int64(d: &DefElem) -> Result<i64> {
    match &d.arg {
        Some(Node::Integer(i)) => Ok(*i as i64),
        Some(Node::Float(s)) => types::int8in(s),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a numeric value", &d.defname
        )),
    }
}

/// What `init_params` works out.
struct Params {
    form: SeqForm,
    last_value: i64,
    is_called: bool,
    reset_state: bool,
    need_rewrite: bool,
    owned_by: Option<Vec<String>>,
}

fn type_range(t: Oid) -> (i64, i64) {
    match t {
        INT2 => (i16::MIN as i64, i16::MAX as i64),
        INT4 => (i32::MIN as i64, i32::MAX as i64),
        _ => (i64::MIN, i64::MAX),
    }
}

/// `init_params`: `old` is the sequence's `pg_sequence` row and current
/// state when altering (`isInit` is false then).
fn init_params(
    cx: &Cx,
    options: &[DefElem],
    for_identity: bool,
    old: Option<(&SeqForm, i64, bool)>,
) -> Result<Params> {
    let is_init = old.is_none();
    let mut p = Params {
        form: old.map_or_else(
            || SeqForm {
                seqtypid: INT8,
                seqstart: 0,
                seqincrement: 1,
                seqmax: 0,
                seqmin: 0,
                seqcache: 1,
                seqcycle: false,
            },
            |o| o.0.clone(),
        ),
        last_value: old.map_or(0, |o| o.1),
        is_called: old.is_some_and(|o| o.2),
        reset_state: is_init,
        need_rewrite: false,
        owned_by: None,
    };
    let seqform = &mut p.form;
    let (mut as_type, mut start, mut restart, mut incr, mut maxv, mut minv, mut cache, mut cycle) =
        (None, None, None, None, None, None, None, None);
    let mut owned = false;
    let (mut reset_max, mut reset_min) = (false, false);
    for d in options {
        let (slot, rewrite): (&mut Option<&DefElem>, bool) = match d.defname.as_str() {
            "as" => (&mut as_type, true),
            "increment" => (&mut incr, true),
            "start" => (&mut start, true),
            "restart" => (&mut restart, true),
            "maxvalue" => (&mut maxv, true),
            "minvalue" => (&mut minv, true),
            "cache" => (&mut cache, true),
            "cycle" => (&mut cycle, true),
            "owned_by" => {
                if owned {
                    return Err(conflicting(cx, d));
                }
                owned = true;
                p.owned_by = Some(match &d.arg {
                    Some(Node::List(l)) => l
                        .iter()
                        .filter_map(|n| match n {
                            Node::String(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                });
                continue;
            }
            "sequence_name" => {
                return Err(cx.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "invalid sequence option SEQUENCE NAME"
                    ),
                    d.location,
                ));
            }
            other => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "option \"%s\" not recognized", other
                ));
            }
        };
        if slot.is_some() {
            return Err(conflicting(cx, d));
        }
        *slot = Some(d);
        p.need_rewrite |= rewrite;
    }

    // AS type
    if let Some(d) = as_type {
        let Some(Node::TypeName(tn)) = &d.arg else {
            return Err(error!(sqlstate::INTERNAL_ERROR, "invalid AS type"));
        };
        let (newtyp, _) = ParseState::new(cx).typename_type_id_and_mod(tn)?;
        if !matches!(newtyp, INT2 | INT4 | INT8) {
            return Err(if for_identity {
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "identity column type must be smallint, integer, or bigint"
                )
            } else {
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "sequence type must be smallint, integer, or bigint"
                )
            });
        }
        if !is_init {
            // the old min/max were the old type's: move to the new type's
            let (lo, hi) = type_range(seqform.seqtypid);
            reset_max = seqform.seqmax == hi;
            reset_min = seqform.seqmin == lo;
        }
        seqform.seqtypid = newtyp;
    }
    // INCREMENT BY
    if let Some(d) = incr {
        seqform.seqincrement = def_get_int64(d)?;
        if seqform.seqincrement == 0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "INCREMENT must not be zero"
            ));
        }
        p.reset_state = true;
    } else if is_init {
        seqform.seqincrement = 1;
    }
    // CYCLE
    if let Some(d) = cycle {
        seqform.seqcycle = matches!(d.arg, Some(Node::Boolean(true)));
        p.reset_state = true;
    } else if is_init {
        seqform.seqcycle = false;
    }
    let (tlo, thi) = type_range(seqform.seqtypid);
    let narrow = seqform.seqtypid != INT8;
    // MAXVALUE (no argument means NO MAXVALUE)
    match maxv {
        Some(d) if d.arg.is_some() => {
            seqform.seqmax = def_get_int64(d)?;
            p.reset_state = true;
        }
        _ if is_init || maxv.is_some() || reset_max => {
            seqform.seqmax = if seqform.seqincrement > 0 || reset_max {
                thi
            } else {
                -1
            };
            p.reset_state = true;
        }
        _ => {}
    }
    if narrow && (seqform.seqmax < tlo || seqform.seqmax > thi) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "MAXVALUE (%lld) is out of range for sequence data type %s",
            seqform.seqmax,
            crate::analyze::format_type_be(cx.cat, cx.sp, seqform.seqtypid)
        ));
    }
    // MINVALUE
    match minv {
        Some(d) if d.arg.is_some() => {
            seqform.seqmin = def_get_int64(d)?;
            p.reset_state = true;
        }
        _ if is_init || minv.is_some() || reset_min => {
            seqform.seqmin = if seqform.seqincrement < 0 || reset_min {
                tlo
            } else {
                1
            };
            p.reset_state = true;
        }
        _ => {}
    }
    if narrow && (seqform.seqmin < tlo || seqform.seqmin > thi) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "MINVALUE (%lld) is out of range for sequence data type %s",
            seqform.seqmin,
            crate::analyze::format_type_be(cx.cat, cx.sp, seqform.seqtypid)
        ));
    }
    if seqform.seqmin >= seqform.seqmax {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "MINVALUE (%lld) must be less than MAXVALUE (%lld)", seqform.seqmin, seqform.seqmax
        ));
    }
    // START WITH
    if let Some(d) = start {
        seqform.seqstart = def_get_int64(d)?;
    } else if is_init {
        seqform.seqstart = if seqform.seqincrement > 0 {
            seqform.seqmin
        } else {
            seqform.seqmax
        };
    }
    if seqform.seqstart < seqform.seqmin {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "START value (%lld) cannot be less than MINVALUE (%lld)",
            seqform.seqstart,
            seqform.seqmin
        ));
    }
    if seqform.seqstart > seqform.seqmax {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "START value (%lld) cannot be greater than MAXVALUE (%lld)",
            seqform.seqstart,
            seqform.seqmax
        ));
    }
    // RESTART [WITH]
    if let Some(d) = restart {
        p.last_value = if d.arg.is_some() {
            def_get_int64(d)?
        } else {
            seqform.seqstart
        };
        p.is_called = false;
        p.reset_state = true;
    } else if is_init {
        p.last_value = seqform.seqstart;
        p.is_called = false;
    }
    // RESTART (or the current value, if changing MIN/MAX)
    if p.last_value < seqform.seqmin {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "RESTART value (%lld) cannot be less than MINVALUE (%lld)",
            p.last_value,
            seqform.seqmin
        ));
    }
    if p.last_value > seqform.seqmax {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "RESTART value (%lld) cannot be greater than MAXVALUE (%lld)",
            p.last_value,
            seqform.seqmax
        ));
    }
    // CACHE
    if let Some(d) = cache {
        seqform.seqcache = def_get_int64(d)?;
        if seqform.seqcache <= 0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "CACHE (%lld) must be greater than zero", seqform.seqcache
            ));
        }
    } else if is_init {
        seqform.seqcache = 1;
    }
    Ok(p)
}

/// `makeRangeVarFromNameList`.
pub(crate) fn range_var_from_names(names: &[String]) -> Result<ast::RangeVar> {
    let (catalogname, schemaname, relname) = match names {
        [r] => (None, None, r),
        [s, r] => (None, Some(s.clone()), r),
        [c, s, r] => (Some(c.clone()), Some(s.clone()), r),
        _ => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "improper relation name (too many dotted names): %s",
                names.join(".")
            ));
        }
    };
    Ok(ast::RangeVar {
        catalogname,
        schemaname,
        relname: relname.clone(),
        inh: true,
        relpersistence: b'p',
        alias: None,
        location: -1,
    })
}

/// `RangeVarGetRelid` with the "does not exist" error.
fn lookup_rel(cx: &Cx, rv: &ast::RangeVar, missing_ok: bool) -> Result<Option<Oid>> {
    cx.cat.range_var_get_relid(
        cx.sp,
        rv.catalogname.as_deref(),
        rv.schemaname.as_deref(),
        &rv.relname,
        missing_ok,
    )
}

/// `process_owned_by`: `OWNED BY table.column` or `NONE`.
fn process_owned_by(
    cat: &CatalogSnapshot,
    cx: &Cx,
    ctx: &QueryCtx,
    seq: Oid,
    owned_by: &[String],
    for_identity: bool,
) -> Result<CatalogSnapshot> {
    let deptype = if for_identity { b'i' } else { b'a' };
    let owner = if let [one] = owned_by {
        if one != "none" {
            return Err(error!(sqlstate::SYNTAX_ERROR, "invalid OWNED BY option")
                .hint("Specify OWNED BY table.column or OWNED BY NONE.", vec![]));
        }
        None
    } else {
        let (attrname, relnames) = owned_by.split_last().expect("OWNED BY names");
        let rv = range_var_from_names(relnames)?;
        let cx2 = Cx {
            cat,
            sp: cx.sp,
            dt: cx.dt,
            sql: cx.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        let tab = lookup_rel(&cx2, &rv, false)?.unwrap();
        let t = cat.rel(tab).unwrap();
        if !matches!(t.relkind, b'r' | b'f' | b'v' | b'p') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "sequence cannot be owned by relation \"%s\"", &t.relname
            )
            .detail(crate::tablecmds::relkind_detail(t.relkind), vec![]));
        }
        let s = cat.rel(seq).unwrap();
        if s.relowner != t.relowner {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "sequence must have same owner as table it is linked to"
            ));
        }
        if s.relnamespace != t.relnamespace {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "sequence must be in same schema as table it is linked to"
            ));
        }
        let Some(att) = cat
            .attribute_by_name(tab, attrname)
            .filter(|a| !a.attisdropped)
        else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", attrname, &t.relname
            ));
        };
        Some((tab, att.attnum))
    };
    if !for_identity && let Some((tab, _)) = cat.sequence_is_owned(ctx.xact, seq, b'i')? {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot change ownership of identity sequence"
        )
        .detail(
            "Sequence \"%s\" is linked to table \"%s\".",
            errors::args![
                cat.rel(seq).unwrap().relname.clone(),
                cat.rel(tab).map_or(String::new(), |r| r.relname.clone())
            ],
        ));
    }
    cat.set_sequence_owner(ctx.xact, seq, owner, deptype)
}

/// `DefineSequence`: the new OID (`None` if IF NOT EXISTS skipped it)
/// and the catalogs after it.
pub(crate) fn create_sequence(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &ast::CreateSeqStmt,
    notices: &mut Vec<PgError>,
) -> Result<(Option<Oid>, Option<CatalogSnapshot>)> {
    create_sequence_owned(cx, ctx, stmt, None, notices)
}

/// [`create_sequence`] for a given owner (`CreateSeqStmt.ownerId`).
fn create_sequence_owned(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &ast::CreateSeqStmt,
    owner: Option<Oid>,
    notices: &mut Vec<PgError>,
) -> Result<(Option<Oid>, Option<CatalogSnapshot>)> {
    let rv = &stmt.sequence;
    let mut made = None;
    let (namespace, persistence) =
        creation_namespace(cx, ctx, rv, &mut made).map_err(|e| cx.pos(e, rv.location))?;
    let cat = made.as_ref().unwrap_or(cx.cat);
    if stmt.if_not_exists
        && let Some(r) = cat.rel_by_name(&rv.relname, namespace)
    {
        crate::extension::check_membership_in_current_extension(cx, ctx, (1259, r.oid, 0))?;
        notices.push(report!(
            Notice,
            sqlstate::DUPLICATE_TABLE,
            "relation \"%s\" already exists, skipping",
            &rv.relname
        ));
        return Ok((None, made));
    }
    let p = init_params(cx, &stmt.options, stmt.for_identity, None)?;
    let def = NewSequence {
        name: rv.relname.clone(),
        namespace,
        owner: owner.unwrap_or(ctx.role),
        persistence,
        form: p.form,
        data: SeqData {
            last_value: p.last_value,
            log_cnt: 0,
            is_called: false,
        },
    };
    let (relid, mut snap) = cat.create_sequence(ctx.xact, &def)?;
    ctx.xact.command_counter_increment()?;
    if let Some(ob) = &p.owned_by {
        snap = process_owned_by(&snap, cx, ctx, relid, ob, stmt.for_identity)?;
        ctx.xact.command_counter_increment()?;
    }
    Ok((Some(relid), Some(snap)))
}

/// `RangeVarCallbackOwnsRelation` and `sequence_open`'s kind check.
pub(crate) fn own_sequence(cx: &Cx, ctx: &QueryCtx, relid: Oid) -> Result<()> {
    let r = cx.cat.rel(relid).unwrap();
    if relid < storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &r.relname
        ));
    }
    if !crate::aclchk::owns(ctx, r.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(r.relkind),
            &r.relname,
        ));
    }
    if r.relkind != b'S' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a sequence", &r.relname
        ));
    }
    Ok(())
}

/// `AlterSequence`.
pub(crate) fn alter_sequence(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &ast::AlterSeqStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let Some(relid) = lookup_rel(cx, &stmt.sequence, stmt.missing_ok)? else {
        notices.push(report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "relation \"%s\" does not exist, skipping",
            &stmt.sequence.relname
        ));
        return Ok(None);
    };
    own_sequence(cx, ctx, relid)?;
    // matches sequence.c AlterSequence: conflicts with nextval's lock
    crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::SHARE_ROW_EXCLUSIVE)?;
    alter_sequence_rel(cx, ctx, relid, &stmt.options, stmt.for_identity)
}

/// [`alter_sequence`] on a sequence we have found and checked.
pub(crate) fn alter_sequence_rel(
    cx: &Cx,
    ctx: &QueryCtx,
    relid: Oid,
    options: &[DefElem],
    for_identity: bool,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let loc = cat.locator(ctx.xact.cluster(), relid)?;
    let old = catalog_form(cat, ctx, relid)?;
    let data = storage::sequence::read(ctx.xact.cluster(), loc)?;
    let p = init_params(
        cx,
        options,
        for_identity,
        Some((&old, data.last_value, data.is_called)),
    )?;
    let rewrite = p.need_rewrite.then_some(SeqData {
        last_value: p.last_value,
        log_cnt: if p.reset_state { 0 } else { data.log_cnt },
        is_called: p.is_called,
    });
    let mut snap = cat.alter_sequence(ctx.xact, relid, &p.form, rewrite)?;
    ctx.xact.command_counter_increment()?;
    ctx.session.seqs.borrow_mut().forget_cached(relid);
    if let Some(ob) = &p.owned_by {
        snap = process_owned_by(&snap, cx, ctx, relid, ob, for_identity)?;
        ctx.xact.command_counter_increment()?;
    }
    Ok(Some(snap))
}

/// `ResetSequence` (TRUNCATE ... RESTART IDENTITY): a new file holding
/// the start value, not yet called; rolled back with the transaction.
// matches src/backend/commands/sequence.c ResetSequence
pub(crate) fn reset_sequence(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
) -> Result<CatalogSnapshot> {
    let form = catalog_form(cat, ctx, relid)?;
    let data = SeqData {
        last_value: form.seqstart,
        log_cnt: 0,
        is_called: false,
    };
    let snap = cat.alter_sequence(ctx.xact, relid, &form, Some(data))?;
    ctx.xact.command_counter_increment()?;
    ctx.session.seqs.borrow_mut().forget_cached(relid);
    Ok(snap)
}

pub(crate) fn catalog_form(cat: &CatalogSnapshot, ctx: &QueryCtx, relid: Oid) -> Result<SeqForm> {
    cat.sequence_form(ctx.xact, relid)?.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for sequence %u", relid
        )
    })
}

/// DROP SEQUENCE (`RemoveRelations`).
fn drop_sequences(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut roots: Vec<(Oid, Oid, i32)> = Vec::new();
    for obj in &stmt.objects {
        let Node::List(names) = obj else {
            return Err(crate::analyze::not_supported("this DROP target"));
        };
        let names: Vec<&str> = names
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let (schema, relname) = cat.deconstruct_qualified_name(&names)?;
        let nsp = match schema {
            Some(s) => cat.lookup_explicit_namespace(cx.sp, s, true)?,
            None => None,
        };
        let relid = match (schema, nsp) {
            (Some(_), Some(n)) => cat.rel_by_name(relname, n).map(|r| r.oid),
            (Some(_), None) => None,
            (None, _) => cat.relname_get_relid(cx.sp, relname),
        };
        let Some(relid) = relid else {
            // DropErrorMsgNonExistent
            match (schema, nsp) {
                (Some(s), None) if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "schema \"%s\" does not exist, skipping",
                    s
                )),
                (Some(s), None) => {
                    return Err(error!(
                        sqlstate::UNDEFINED_SCHEMA,
                        "schema \"%s\" does not exist", s
                    ));
                }
                _ if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "sequence \"%s\" does not exist, skipping",
                    relname
                )),
                _ => {
                    return Err(error!(
                        sqlstate::UNDEFINED_TABLE,
                        "sequence \"%s\" does not exist", relname
                    ));
                }
            }
            continue;
        };
        let rel = cat.rel(relid).unwrap();
        // RangeVarCallbackForDropRelation
        if rel.relkind != b'S' {
            let mut e = error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a sequence", relname
            );
            if let Some(h) = crate::utility::wrong_kind_hint(rel.relkind) {
                e = e.hint(h, vec![]);
            }
            return Err(e);
        }
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be owner of sequence %s", relname
            ));
        }
        crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        if !roots.contains(&(PG_CLASS, relid, 0)) {
            roots.push((PG_CLASS, relid, 0));
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = stmt.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}

// --- serial and identity columns (parse_utilcmd.c) ---------------------------

/// The integer type a `serial` pseudo-type stands for.
fn serial_type(tn: &ast::TypeName) -> Option<Oid> {
    if tn.names.len() != 1 || tn.pct_type {
        return None;
    }
    match tn.names[0].as_str() {
        "smallserial" | "serial2" => Some(INT2),
        "serial" | "serial4" => Some(INT4),
        "bigserial" | "serial8" => Some(INT8),
        _ => None,
    }
}

fn int_type_name(t: Oid) -> &'static str {
    match t {
        INT2 => "int2",
        INT4 => "int4",
        _ => "int8",
    }
}

/// `makeTypeNameFromOid`.
fn type_name_of(cat: &CatalogSnapshot, typ: Oid) -> ast::TypeName {
    let t = cat.typ(typ);
    ast::TypeName {
        names: vec![
            t.and_then(|t| cat.namespace(t.typnamespace))
                .map_or(String::new(), |n| n.nspname.clone()),
            t.map_or(String::new(), |t| t.typname.clone()),
        ],
        location: -1,
        ..Default::default()
    }
}

fn system_type(name: &str, location: i32) -> ast::TypeName {
    ast::TypeName {
        names: vec!["pg_catalog".into(), name.into()],
        location,
        ..Default::default()
    }
}

fn is_identity_or_serial(c: &ast::ColumnDef) -> bool {
    serial_type(&c.type_name).is_some()
        || c.constraints
            .iter()
            .any(|k| k.contype == ast::ConstrType::Identity)
}

/// Whether CREATE TABLE `stmt` has serial or identity columns. A foreign
/// table's LIKE never copies identity.
// matches src/backend/parser/parse_utilcmd.c transformTableLikeClause (!cxt->isforeign)
pub(crate) fn has_serial(stmt: &ast::CreateStmt, foreign: bool) -> bool {
    stmt.table_elts.iter().any(|e| match e {
        ast::TableElt::ColumnDef(c) => is_identity_or_serial(c),
        ast::TableElt::TableLikeClause(l) => !foreign && crate::likeclause::wants_identity(l),
        _ => false,
    })
}

/// A sequence made for a column, and what to do with it after the table.
struct ColSeq {
    column: String,
    seq: ast::CreateSeqStmt,
    /// `ATTRIBUTE_IDENTITY_*` for identity columns, 0 for serial.
    identity: u8,
}

/// The table a column is made for.
struct TableInfo<'a> {
    relname: &'a str,
    nsp: Oid,
    nspname: &'a str,
    persistence: u8,
    /// The owner the sequences get (an existing table's), else the user.
    owner: Option<Oid>,
}

/// `generateSerialExtraStmts`: the CREATE SEQUENCE for a column.
fn generate_serial_stmt(
    cx: &Cx,
    cat: &CatalogSnapshot,
    t: &TableInfo,
    colname: &str,
    seqtypid: Oid,
    options: &[DefElem],
    for_identity: bool,
) -> Result<ast::CreateSeqStmt> {
    let mut opts: Vec<DefElem> = Vec::new();
    let (mut name_el, mut logged_el): (Option<&DefElem>, Option<&DefElem>) = (None, None);
    for d in options {
        match d.defname.as_str() {
            "sequence_name" => {
                if name_el.is_some() {
                    return Err(conflicting(cx, d));
                }
                name_el = Some(d);
            }
            "logged" | "unlogged" => {
                if logged_el.is_some() {
                    return Err(conflicting(cx, d));
                }
                logged_el = Some(d);
            }
            _ => opts.push(d.clone()),
        }
    }
    let (snamespace, sname) = match name_el {
        Some(d) => {
            let names: Vec<String> = match &d.arg {
                Some(Node::List(l)) => l
                    .iter()
                    .filter_map(|n| match n {
                        Node::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let r = range_var_from_names(&names)?;
            (
                r.schemaname.unwrap_or_else(|| t.nspname.to_string()),
                r.relname,
            )
        }
        None => (
            t.nspname.to_string(),
            crate::indexcmds::choose_relation_name(cat, t.relname, colname, "seq", t.nsp, false),
        ),
    };
    let mut seqpersistence = t.persistence;
    if let Some(d) = logged_el {
        if t.persistence == b't' {
            return Err(cx.pos(
                error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot set logged status of a temporary sequence"
                ),
                d.location,
            ));
        }
        seqpersistence = if d.defname == "logged" { b'p' } else { b'u' };
    }
    // the AS clause first, so a user's own is the redundant one
    opts.insert(
        0,
        DefElem {
            defnamespace: None,
            defname: "as".into(),
            arg: Some(Node::TypeName(Box::new(type_name_of(cat, seqtypid)))),
            defaction: ast::DefElemAction::Unspec,
            location: -1,
        },
    );
    Ok(ast::CreateSeqStmt {
        sequence: ast::RangeVar {
            catalogname: None,
            schemaname: Some(snamespace),
            relname: sname,
            inh: true,
            relpersistence: seqpersistence,
            alias: None,
            location: -1,
        },
        options: opts,
        for_identity,
        if_not_exists: false,
    })
}

fn not_null_constraint() -> ast::Constraint {
    ast::Constraint {
        contype: ast::ConstrType::NotNull,
        is_enforced: true,
        initially_valid: true,
        location: -1,
        ..Default::default()
    }
}

/// `nextval('schema.seq'::regclass)` as the parser would give it.
fn nextval_default(snamespace: &str, sname: &str) -> ast::Constraint {
    let q = |s| guc::quote_identifier(s, false);
    let cast = ast::TypeCast {
        arg: Node::AConst(ast::AConst {
            val: Some(ast::Value::String(format!(
                "{}.{}",
                q(snamespace),
                q(sname)
            ))),
            location: -1,
        }),
        type_name: system_type("regclass", -1),
        location: -1,
    };
    let call = ast::FuncCall {
        funcname: vec!["pg_catalog".into(), "nextval".into()],
        args: vec![Node::TypeCast(Box::new(cast))],
        agg_order: Vec::new(),
        agg_filter: None,
        over: None,
        ignore_nulls: 0,
        agg_within_group: false,
        agg_star: false,
        agg_distinct: false,
        func_variadic: false,
        funcformat: ast::CoercionForm::ExplicitCall,
        location: -1,
    };
    ast::Constraint {
        contype: ast::ConstrType::Default,
        raw_expr: Some(Node::FuncCall(Box::new(call))),
        location: -1,
        ..Default::default()
    }
}

fn sub_cx<'a>(cx: &Cx<'a>, cat: &'a CatalogSnapshot) -> Cx<'a> {
    Cx {
        cat,
        sp: cx.sp,
        dt: cx.dt,
        sql: cx.sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    }
}

/// The serial and identity part of `transformColumnDefinition`: `col`
/// becomes a plain column (serial: integer type with a `nextval` default
/// and NOT NULL; identity: NOT NULL), and its sequences are returned.
/// With `alter`, an identity column also gets the `nextval` default (so
/// ADD COLUMN fills the existing rows); the caller removes it afterwards.
fn transform_column(
    cx: &Cx,
    cat: &CatalogSnapshot,
    t: &TableInfo,
    col: &mut ast::ColumnDef,
    alter: bool,
) -> Result<Vec<ColSeq>> {
    let mut items = Vec::new();
    let ps = ParseState::new(cx);
    if let Some(ty) = serial_type(&col.type_name) {
        if !col.type_name.array_bounds.is_empty() {
            return Err(cx.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "array of serial is not implemented"
                ),
                col.type_name.location,
            ));
        }
        col.type_name.names = vec!["pg_catalog".into(), int_type_name(ty).into()];
        let seq = generate_serial_stmt(cx, cat, t, &col.colname, ty, &[], false)?;
        let sv = &seq.sequence;
        col.constraints.push(nextval_default(
            sv.schemaname.as_deref().unwrap_or_default(),
            &sv.relname,
        ));
        col.constraints.push(not_null_constraint());
        items.push(ColSeq {
            column: col.colname.clone(),
            seq,
            identity: 0,
        });
    }
    let (mut saw_default, mut saw_identity, mut saw_generated) = (false, false, false);
    // serial and identity columns need NOT NULL: a NULL conflicts at its own position
    let (mut saw_nullable, mut need_notnull) = (false, !items.is_empty());
    let conflict = |loc: i32| {
        cx.pos(
            error!(
                sqlstate::SYNTAX_ERROR,
                "conflicting NULL/NOT NULL declarations for column \"%s\" of table \"%s\"",
                &col.colname,
                t.relname
            ),
            loc,
        )
    };
    for i in 0..col.constraints.len() {
        let c = col.constraints[i].clone();
        match c.contype {
            ast::ConstrType::Null => {
                if need_notnull {
                    return Err(conflict(c.location));
                }
                saw_nullable = true;
            }
            ast::ConstrType::Default => saw_default = true,
            ast::ConstrType::Generated => saw_generated = true,
            ast::ConstrType::Identity => {
                let (typid, _) = ps.typename_type_id_and_mod(&col.type_name)?;
                if saw_identity {
                    return Err(cx.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "multiple identity specifications for column \"%s\" of table \"%s\"",
                            &col.colname,
                            t.relname
                        ),
                        c.location,
                    ));
                }
                let seq = generate_serial_stmt(cx, cat, t, &col.colname, typid, &c.options, true)?;
                if alter {
                    let sv = &seq.sequence;
                    col.constraints.push(nextval_default(
                        sv.schemaname.as_deref().unwrap_or_default(),
                        &sv.relname,
                    ));
                }
                items.push(ColSeq {
                    column: col.colname.clone(),
                    seq,
                    identity: c.generated_when,
                });
                saw_identity = true;
                if saw_nullable {
                    return Err(conflict(c.location));
                }
                need_notnull = true;
                // always NOT NULL
                col.constraints[i] = not_null_constraint();
            }
            _ => {}
        }
        if saw_default && saw_identity {
            return Err(cx.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "both default and identity specified for column \"%s\" of table \"%s\"",
                    &col.colname,
                    t.relname
                ),
                c.location,
            ));
        }
        if saw_identity && saw_generated {
            return Err(cx.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "both identity and generation expression specified for column \"%s\" of table \"%s\"",
                    &col.colname,
                    t.relname
                ),
                c.location,
            ));
        }
    }
    Ok(items)
}

/// Make the sequences of `items` (the statements before the table).
fn create_col_sequences(
    cx: &Cx,
    ctx: &QueryCtx,
    cur: &mut Option<CatalogSnapshot>,
    items: &[ColSeq],
    owner: Option<Oid>,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    for it in items {
        let c = cur.as_ref().unwrap_or(cx.cat);
        let (_, snap) = create_sequence_owned(&sub_cx(cx, c), ctx, &it.seq, owner, notices)?;
        if let Some(snap) = snap {
            *cur = Some(snap);
        }
    }
    Ok(())
}

/// ALTER SEQUENCE ... OWNED BY for each of `items`, once the table has
/// its columns; then the identity marks. `drop_default`: also forget the
/// temporary default of identity columns made by ADD COLUMN.
fn finish_col_sequences(
    cx: &Cx,
    ctx: &QueryCtx,
    cur: &mut Option<CatalogSnapshot>,
    items: &[ColSeq],
    t: &TableInfo,
    drop_default: bool,
) -> Result<()> {
    for it in items {
        let c = cur.as_ref().unwrap_or(cx.cat);
        let sv = &it.seq.sequence;
        let seq_nsp = c
            .namespace_by_name(sv.schemaname.as_deref().unwrap_or_default())
            .map_or(t.nsp, |n| n.oid);
        let seqid = c.rel_by_name(&sv.relname, seq_nsp).map(|r| r.oid).unwrap();
        let owned_by = [
            t.nspname.to_string(),
            t.relname.to_string(),
            it.column.clone(),
        ];
        let mut snap = process_owned_by(
            c,
            &sub_cx(cx, c),
            ctx,
            seqid,
            &owned_by,
            it.seq.for_identity,
        )?;
        ctx.xact.command_counter_increment()?;
        if it.identity != 0 {
            let relid = snap.rel_by_name(t.relname, t.nsp).map(|r| r.oid).unwrap();
            let attnum = snap.attribute_by_name(relid, &it.column).unwrap().attnum;
            if drop_default {
                snap = snap.set_default(ctx.xact, relid, attnum, None)?;
                ctx.xact.command_counter_increment()?;
            }
            snap = snap.set_attidentity(ctx.xact, relid, attnum, it.identity)?;
            ctx.xact.command_counter_increment()?;
        }
        *cur = Some(snap);
    }
    Ok(())
}

/// CREATE TABLE with serial or identity columns (`transformCreateStmt`):
/// the sequences first, then the table, then OWNED BY and the identity
/// marks.
pub(crate) fn create_serial_table(
    cx: &Cx,
    stmt: &ast::CreateStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    kind: u8,
    foreign: Option<&ast::CreateForeignTableStmt>,
) -> Result<Option<CatalogSnapshot>> {
    let rv = &stmt.relation;
    let mut made = None;
    let (nsp, persistence) =
        creation_namespace(cx, ctx, rv, &mut made).map_err(|e| cx.pos(e, rv.location))?;
    let cat0 = made.as_ref().unwrap_or(cx.cat);
    let cx0 = sub_cx(cx, cat0);
    if stmt.if_not_exists && cat0.rel_by_name(&rv.relname, nsp).is_some() {
        return crate::utility::create_relation_ext(&cx0, stmt, ctx, notices, kind, foreign);
    }
    let nspname = cat0
        .namespace(nsp)
        .map_or(String::new(), |n| n.nspname.clone());
    let t = TableInfo {
        relname: &rv.relname,
        nsp,
        nspname: &nspname,
        persistence,
        owner: None,
    };
    let mut stmt2 = stmt.clone();
    let mut items: Vec<ColSeq> = Vec::new();
    for elt in &mut stmt2.table_elts {
        match elt {
            ast::TableElt::ColumnDef(col) => {
                let has_identity = col
                    .constraints
                    .iter()
                    .any(|k| k.contype == ast::ConstrType::Identity);
                if has_identity {
                    let what = if stmt.of_typename.is_some() {
                        Some("typed tables")
                    } else if stmt.partbound.is_some() {
                        Some("partitions")
                    } else {
                        None
                    };
                    if let Some(what) = what {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "identity columns are not supported on %s", what
                        ));
                    }
                }
                items.extend(transform_column(&cx0, cat0, &t, col, false)?);
                // MergeAttributes: an identity column can't override a
                // parent's generated one.
                if has_identity {
                    for p in &stmt.inh_relations {
                        if let Ok(Some(pid)) = cat0.range_var_get_relid(
                            cx0.sp,
                            p.catalogname.as_deref(),
                            p.schemaname.as_deref(),
                            &p.relname,
                            true,
                        ) && cat0
                            .attribute_by_name(pid, &col.colname)
                            .is_some_and(|a| a.attgenerated != 0)
                        {
                            ctx.session.notices.borrow_mut().push(report!(
                                Notice,
                                sqlstate::SUCCESSFUL_COMPLETION,
                                "merging column \"%s\" with inherited definition",
                                &col.colname
                            ));
                            return Err(error!(
                                sqlstate::INVALID_COLUMN_DEFINITION,
                                "column \"%s\" inherits from generated column but specifies identity",
                                &col.colname
                            ));
                        }
                    }
                }
            }
            // LIKE ... INCLUDING IDENTITY: new sequences with the same options
            ast::TableElt::TableLikeClause(l)
                if kind != b'f' && crate::likeclause::wants_identity(l) =>
            {
                for (column, typid, opts, identity) in
                    crate::likeclause::identity_columns(&cx0, ctx, l)?
                {
                    let seq = generate_serial_stmt(&cx0, cat0, &t, &column, typid, &opts, true)?;
                    items.push(ColSeq {
                        column,
                        seq,
                        identity,
                    });
                }
            }
            _ => {}
        }
    }
    let mut cur: Option<CatalogSnapshot> = made;
    create_col_sequences(cx, ctx, &mut cur, &items, None, notices)?;
    let c = cur.as_ref().unwrap_or(cx.cat);
    if let Some(snap) =
        crate::utility::create_relation_ext(&sub_cx(cx, c), &stmt2, ctx, notices, kind, foreign)?
    {
        cur = Some(snap);
    }
    ctx.xact.command_counter_increment()?;
    finish_col_sequences(cx, ctx, &mut cur, &items, &t, false)?;
    Ok(cur)
}

// --- ALTER TABLE, ALTER SEQUENCE, RENAME, SET SCHEMA -------------------------

/// Whether the ALTER TABLE command is one this module runs (or, for
/// ALTER COLUMN TYPE, may have to: the column may be an identity one).
fn identity_cmd(c: &ast::AlterTableCmd) -> bool {
    use ast::AlterTableType as T;
    match c.subtype {
        T::AddIdentity
        | T::SetIdentity
        | T::DropIdentity
        | T::AlterColumnType
        | T::DropNotNull
        | T::ColumnDefault => true,
        T::AddColumn => matches!(&c.def, Some(Node::ColumnDef(d)) if is_identity_or_serial(d)),
        _ => false,
    }
}

/// `RangeVarCallbackForAlterRelation` for a sequence, or (`kind`: None)
/// for a table the caller checks: ownership and system catalogs.
fn check_alter_target(cx: &Cx, ctx: &QueryCtx, relid: Oid, sequence: bool) -> Result<()> {
    let r = cx.cat.rel(relid).unwrap();
    if !crate::aclchk::owns(ctx, r.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(r.relkind),
            &r.relname,
        ));
    }
    if relid < storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", &r.relname
        ));
    }
    if sequence && r.relkind != b'S' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a sequence", &r.relname
        ));
    }
    Ok(())
}

fn skip_missing(notices: &mut Vec<PgError>, relname: &str) {
    notices.push(report!(
        Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        "relation \"%s\" does not exist, skipping",
        relname
    ));
}

/// ALTER SEQUENCE ... OWNER TO / SET LOGGED / SET UNLOGGED.
fn alter_sequence_cmds(
    cx: &Cx,
    stmt: &ast::AlterTableStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    use ast::AlterTableType as T;
    let Some(relid) = lookup_rel(cx, &stmt.relation, stmt.missing_ok)? else {
        skip_missing(notices, &stmt.relation.relname);
        return Ok(None);
    };
    check_alter_target(cx, ctx, relid, true)?;
    let mut cur: Option<CatalogSnapshot> = None;
    for cmd in &stmt.cmds {
        let c = cur.as_ref().unwrap_or(cx.cat);
        let cxc = sub_cx(cx, c);
        let next = match cmd.subtype {
            T::SetLogged | T::SetUnLogged => {
                let rel = c.rel(relid).unwrap();
                let to = if cmd.subtype == T::SetLogged {
                    b'p'
                } else {
                    b'u'
                };
                if rel.relpersistence == b't' {
                    let mut e = error!(
                        sqlstate::INVALID_TABLE_DEFINITION,
                        "cannot change logged status of table \"%s\" because it is temporary",
                        &rel.relname
                    );
                    e.schema = c.namespace(rel.relnamespace).map(|n| n.nspname.clone());
                    e.table = Some(rel.relname.clone());
                    return Err(e);
                }
                if rel.relpersistence == to {
                    None
                } else {
                    Some(c.set_sequence_persistence(ctx.xact, relid, to)?)
                }
            }
            // OWNER TO, and the "cannot be performed" errors
            _ => {
                let one = ast::AlterTableStmt {
                    relation: stmt.relation.clone(),
                    cmds: vec![cmd.clone()],
                    objtype: ObjectType::Table,
                    missing_ok: false,
                };
                crate::tablecmds::alter_table(&cxc, &one, ctx, notices)?
            }
        };
        ctx.xact.command_counter_increment()?;
        if next.is_some() {
            cur = next;
        }
    }
    Ok(cur)
}

/// ALTER SEQUENCE ... RENAME TO.
fn rename_sequence(
    cx: &Cx,
    stmt: &ast::RenameStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let rv = stmt.relation.as_ref().unwrap();
    let Some(relid) = lookup_rel(cx, rv, stmt.missing_ok)? else {
        skip_missing(notices, &rv.relname);
        return Ok(None);
    };
    check_alter_target(cx, ctx, relid, true)?;
    Ok(Some(cx.cat.rename_relation(
        ctx.xact,
        relid,
        &stmt.newname,
    )?))
}

/// ALTER SEQUENCE ... SET SCHEMA.
fn set_schema_sequence(
    cx: &Cx,
    stmt: &ast::AlterObjectSchemaStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let rv = stmt.relation.as_ref().unwrap();
    let Some(relid) = lookup_rel(cx, rv, stmt.missing_ok)? else {
        skip_missing(notices, &rv.relname);
        return Ok(None);
    };
    check_alter_target(cx, ctx, relid, true)?;
    // AlterTableNamespace: an owned sequence moves with its table only
    for ty in *b"ai" {
        if let Some((tab, _)) = cx.cat.sequence_is_owned(ctx.xact, relid, ty)? {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot move an owned sequence into another schema"
            )
            .detail(
                "Sequence \"%s\" is linked to table \"%s\".",
                errors::args![
                    &rv.relname,
                    cx.cat.rel(tab).map_or("", |r| r.relname.as_str())
                ],
            ));
        }
    }
    crate::tablecmds::set_schema(cx, stmt, ctx, notices)
}

fn column_error(col: &str, rel: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_COLUMN,
        "column \"%s\" of relation \"%s\" does not exist", col, rel
    )
}

/// The ONLY / partition checks that open ATExecAddIdentity,
/// ATExecSetIdentity and ATExecDropIdentity (`what` is the middle of the
/// message: "add identity to", b's',
/// b'd').
fn identity_partition_checks(
    c: &CatalogSnapshot,
    relid: Oid,
    recurse: bool,
    what: u8,
) -> Result<()> {
    let rel = c.rel(relid).unwrap();
    if rel.relkind == b'p' && !recurse {
        let e = match what {
            b'a' => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot add identity to a column of only the partitioned table"
            ),
            b's' => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot change identity column of only the partitioned table"
            ),
            _ => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot drop identity from a column of only the partitioned table"
            ),
        };
        return Err(e.hint("Do not specify the ONLY keyword.", vec![]));
    }
    if rel.relispartition {
        return Err(match what {
            b'a' => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot add identity to a column of a partition"
            ),
            b's' => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot change identity column of a partition"
            ),
            _ => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot drop identity from a column of a partition"
            ),
        });
    }
    Ok(())
}

/// The partitions of `relid`, whose identity `f` checks and sets to what it
/// returns (the recursion of the ATExec*Identity functions).
fn identity_in_partitions(
    c: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    colname: &str,
    mut f: impl FnMut(&CatalogSnapshot, &catalog::PgAttribute, &str) -> Result<Option<u8>>,
) -> Result<Option<CatalogSnapshot>> {
    let mut cur: Option<CatalogSnapshot> = None;
    for child in c.find_all_inheritors(relid).into_iter().skip(1) {
        let sn = cur.as_ref().unwrap_or(c);
        let rn = sn.rel(child).unwrap().relname.clone();
        let att = sn
            .attribute_by_name(child, colname)
            .filter(|a| !a.attisdropped)
            .cloned()
            .ok_or_else(|| column_error(colname, &rn))?;
        if let Some(i) = f(sn, &att, &rn)? {
            cur = Some(sn.set_attidentity(ctx.xact, child, att.attnum, i)?);
            ctx.xact.command_counter_increment()?;
        }
    }
    Ok(cur)
}

/// The checks of ATExecAddIdentity on a column.
fn add_identity_checks(c: &CatalogSnapshot, att: &catalog::PgAttribute, rn: &str) -> Result<()> {
    let colname = &att.attname;
    if att.attnum <= 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter system column \"%s\"", colname
        ));
    }
    let prereq = |m: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            m,
            errors::args![colname.clone(), rn.to_string()],
        )
    };
    if !att.attnotnull {
        return Err(prereq(
            "column \"%s\" of relation \"%s\" must be declared NOT NULL before identity can be added",
        ));
    }
    // matches commands/tablecmds.c ATExecAddIdentity
    if let Some(k) = c.not_null_constraint(att.attrelid, att.attnum)
        && !k.convalidated
    {
        return Err(crate::tablecmds::incompatible_not_valid(&k.conname, rn));
    }
    if att.attidentity != 0 {
        return Err(prereq(
            "column \"%s\" of relation \"%s\" is already an identity column",
        ));
    }
    if att.atthasdef {
        return Err(prereq(
            "column \"%s\" of relation \"%s\" already has a default value",
        ));
    }
    Ok(())
}

/// ALTER TABLE with serial or identity columns or identity commands: the
/// commands run one at a time, each after the sequences it needs.
// ponytail: stock runs all commands' sequences first and the commands in
// phases; here each command is its own step.
fn alter_table_identity(
    cx: &Cx,
    stmt: &ast::AlterTableStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    use ast::AlterTableType as T;
    let Some(relid) = lookup_rel(cx, &stmt.relation, stmt.missing_ok)? else {
        return crate::tablecmds::alter_table(cx, stmt, ctx, notices);
    };
    if !matches!(cx.cat.rel(relid).unwrap().relkind, b'r' | b'f' | b'p') {
        return crate::tablecmds::alter_table(cx, stmt, ctx, notices);
    }
    // Only statements that touch identity or serial columns run step by
    // step; the rest keep tablecmds' phases.
    let needs = stmt.cmds.iter().any(|c| match c.subtype {
        T::AddIdentity | T::SetIdentity | T::DropIdentity => true,
        T::AddColumn => matches!(&c.def, Some(Node::ColumnDef(d)) if is_identity_or_serial(d)),
        _ => cx
            .cat
            .attribute_by_name(relid, c.name.as_deref().unwrap_or_default())
            .is_some_and(|a| a.attidentity != 0),
    });
    if !needs {
        return crate::tablecmds::alter_table(cx, stmt, ctx, notices);
    }
    check_alter_target(cx, ctx, relid, false)?;
    let mut cur: Option<CatalogSnapshot> = None;
    for cmd in &stmt.cmds {
        let c = cur.as_ref().unwrap_or(cx.cat);
        let cxc = sub_cx(cx, c);
        let rel = c.rel(relid).unwrap();
        let nspname = c
            .namespace(rel.relnamespace)
            .map_or(String::new(), |n| n.nspname.clone());
        let t = TableInfo {
            relname: &rel.relname,
            nsp: rel.relnamespace,
            nspname: &nspname,
            persistence: rel.relpersistence,
            owner: Some(rel.relowner),
        };
        let one = |cmd: ast::AlterTableCmd| ast::AlterTableStmt {
            relation: stmt.relation.clone(),
            cmds: vec![cmd],
            objtype: stmt.objtype,
            missing_ok: stmt.missing_ok,
        };
        let colname = cmd.name.clone().unwrap_or_default();
        let att = c
            .attribute_by_name(relid, &colname)
            .filter(|a| !a.attisdropped)
            .cloned();
        let next = match cmd.subtype {
            T::AddColumn => {
                let Some(Node::ColumnDef(def)) = &cmd.def else {
                    unreachable!()
                };
                let exists = c
                    .attribute_by_name(relid, &def.colname)
                    .is_some_and(|a| a.attnum > 0);
                if !is_identity_or_serial(def) || (cmd.missing_ok && exists) {
                    crate::tablecmds::alter_table(&cxc, &one(cmd.clone()), ctx, notices)?
                } else {
                    let mut def2 = (**def).clone();
                    let items = transform_column(&cxc, c, &t, &mut def2, true)?;
                    if items.iter().any(|i| i.identity != 0)
                        && stmt.relation.inh
                        && rel.relkind != b'p'
                        && !c.inheritance_children(relid).is_empty()
                    {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "cannot recursively add identity column to table that has child tables"
                        ));
                    }
                    let mut inner: Option<CatalogSnapshot> = None;
                    create_col_sequences(&cxc, ctx, &mut inner, &items, t.owner, notices)?;
                    let c2 = inner.as_ref().unwrap_or(c);
                    let mut cmd2 = cmd.clone();
                    cmd2.def = Some(Node::ColumnDef(Box::new(def2)));
                    let r =
                        crate::tablecmds::alter_table(&sub_cx(cx, c2), &one(cmd2), ctx, notices)?;
                    if let Some(s) = r {
                        inner = Some(s);
                    }
                    ctx.xact.command_counter_increment()?;
                    finish_col_sequences(&cxc, ctx, &mut inner, &items, &t, true)?;
                    // partitions take the identity too (ATExecAddColumn recursing)
                    if rel.relkind == b'p' && stmt.relation.inh {
                        for it in items.iter().filter(|i| i.identity != 0) {
                            let c3 = inner.as_ref().unwrap_or(c);
                            let mut n =
                                identity_in_partitions(c3, ctx, relid, &it.column, |_, _, _| {
                                    Ok(Some(it.identity))
                                })?;
                            // the temporary nextval default goes as well
                            for ch in c3.find_all_inheritors(relid).into_iter().skip(1) {
                                let sn = n.as_ref().unwrap_or(c3);
                                if let Some(a) =
                                    sn.attribute_by_name(ch, &it.column).map(|a| a.attnum)
                                {
                                    n = Some(sn.set_default(ctx.xact, ch, a, None)?);
                                    ctx.xact.command_counter_increment()?;
                                }
                            }
                            inner = n.or(inner);
                        }
                    }
                    inner
                }
            }
            T::AddIdentity => {
                let Some(Node::Constraint(def)) = &cmd.def else {
                    unreachable!()
                };
                let rn = &rel.relname;
                identity_partition_checks(c, relid, stmt.relation.inh, b'a')?;
                let Some(att) = att else {
                    return Err(column_error(&colname, rn));
                };
                let seq =
                    generate_serial_stmt(&cxc, c, &t, &colname, att.atttypid, &def.options, true)?;
                let items = [ColSeq {
                    column: colname.clone(),
                    seq,
                    identity: def.generated_when,
                }];
                let mut inner: Option<CatalogSnapshot> = None;
                create_col_sequences(&cxc, ctx, &mut inner, &items, t.owner, notices)?;
                add_identity_checks(c, &att, rn)?;
                finish_col_sequences(&cxc, ctx, &mut inner, &items, &t, false)?;
                if rel.relkind == b'p' {
                    let c3 = inner.as_ref().unwrap_or(c);
                    inner = identity_in_partitions(c3, ctx, relid, &colname, |cc, a, rn| {
                        add_identity_checks(cc, a, rn)?;
                        Ok(Some(def.generated_when))
                    })?
                    .or(inner);
                }
                inner
            }
            T::SetIdentity => {
                let rn = &rel.relname;
                identity_partition_checks(c, relid, stmt.relation.inh, b's')?;
                let Some(att) = att else {
                    return Err(column_error(&colname, rn));
                };
                let defs: Vec<DefElem> = match &cmd.def {
                    Some(Node::List(l)) => l
                        .iter()
                        .filter_map(|n| match n {
                            Node::DefElem(d) => Some((**d).clone()),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let (generated, seqopts): (Vec<_>, Vec<_>) =
                    defs.into_iter().partition(|d| d.defname == "generated");
                let mut inner: Option<CatalogSnapshot> = None;
                if let Some(seq) = c.identity_sequence(relid, att.attnum)
                    && !seqopts.is_empty()
                {
                    inner = alter_sequence_rel(&cxc, ctx, seq, &seqopts, true)?;
                }
                // ATExecSetIdentity
                if generated.len() > 1 {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "conflicting or redundant options"
                    ));
                }
                if att.attnum <= 0 {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot alter system column \"%s\"", &colname
                    ));
                }
                if att.attidentity == 0 {
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "column \"%s\" of relation \"%s\" is not an identity column", &colname, rn
                    ));
                }
                if let Some(g) = generated.first() {
                    let Some(Node::Integer(w)) = &g.arg else {
                        unreachable!()
                    };
                    let c2 = inner.as_ref().unwrap_or(c);
                    let w = *w as u8;
                    let mut n = c2.set_attidentity(ctx.xact, relid, att.attnum, w)?;
                    if rel.relkind == b'p' {
                        ctx.xact.command_counter_increment()?;
                        n = identity_in_partitions(&n, ctx, relid, &colname, |_, a, rn| {
                            if a.attidentity == 0 {
                                return Err(error!(
                                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                    "column \"%s\" of relation \"%s\" is not an identity column",
                                    &a.attname,
                                    rn
                                ));
                            }
                            Ok(Some(w))
                        })?
                        .unwrap_or(n);
                    }
                    inner = Some(n);
                }
                inner
            }
            T::DropIdentity => {
                let rn = &rel.relname;
                identity_partition_checks(c, relid, stmt.relation.inh, b'd')?;
                let Some(att) = att else {
                    return Err(column_error(&colname, rn));
                };
                if att.attnum <= 0 {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot alter system column \"%s\"", &colname
                    ));
                }
                if att.attidentity == 0 {
                    if !cmd.missing_ok {
                        return Err(error!(
                            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            "column \"%s\" of relation \"%s\" is not an identity column",
                            &colname,
                            rn
                        ));
                    }
                    notices.push(report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "column \"%s\" of relation \"%s\" is not an identity column, skipping",
                        &colname,
                        rn
                    ));
                    None
                } else {
                    let seq = c.identity_sequence(relid, att.attnum).ok_or_else(|| {
                        error!(
                            sqlstate::INTERNAL_ERROR,
                            "no identity sequence found for column \"%s\" of relation \"%s\"",
                            &colname,
                            rn
                        )
                    })?;
                    let mut s1 = c.set_attidentity(ctx.xact, relid, att.attnum, 0)?;
                    ctx.xact.command_counter_increment()?;
                    if rel.relkind == b'p' {
                        s1 = identity_in_partitions(&s1, ctx, relid, &colname, |_, a, rn| {
                            if a.attidentity == 0 {
                                return Err(error!(
                                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                    "column \"%s\" of relation \"%s\" is not an identity column",
                                    &a.attname,
                                    rn
                                ));
                            }
                            Ok(Some(0))
                        })?
                        .unwrap_or(s1);
                    }
                    let s2 = s1.set_sequence_owner(ctx.xact, seq, None, b'i')?;
                    ctx.xact.command_counter_increment()?;
                    let mut notes = Vec::new();
                    Some(crate::typecmds::perform_deletion(
                        &sub_cx(cx, &s2),
                        ctx,
                        &[(PG_CLASS, seq, 0)],
                        false,
                        &mut notes,
                    )?)
                }
            }
            T::DropNotNull | T::ColumnDefault
                if att.as_ref().is_some_and(|a| a.attidentity != 0) =>
            {
                let mut e = error!(
                    sqlstate::SYNTAX_ERROR,
                    "column \"%s\" of relation \"%s\" is an identity column",
                    &colname,
                    &rel.relname
                );
                if cmd.subtype == T::ColumnDefault && cmd.def.is_none() {
                    e = e.hint(
                        "Use %s instead.",
                        errors::args!["ALTER TABLE ... ALTER COLUMN ... DROP IDENTITY"],
                    );
                }
                return Err(e);
            }
            T::AlterColumnType if att.as_ref().is_some_and(|a| a.attidentity != 0) => {
                // the identity sequence follows the column's type
                let a = att.as_ref().unwrap();
                let mut inner: Option<CatalogSnapshot> = None;
                if let (Some(seq), Some(Node::ColumnDef(d))) =
                    (c.identity_sequence(relid, a.attnum), &cmd.def)
                {
                    let opt = DefElem {
                        defnamespace: None,
                        defname: "as".into(),
                        arg: Some(Node::TypeName(Box::new(d.type_name.clone()))),
                        defaction: ast::DefElemAction::Unspec,
                        location: -1,
                    };
                    inner = alter_sequence_rel(&cxc, ctx, seq, &[opt], true)?;
                    ctx.xact.command_counter_increment()?;
                }
                let c2 = inner.as_ref().unwrap_or(c);
                let r = crate::tablecmds::alter_table(
                    &sub_cx(cx, c2),
                    &one(cmd.clone()),
                    ctx,
                    notices,
                )?;
                r.or(inner)
            }
            _ => crate::tablecmds::alter_table(&cxc, &one(cmd.clone()), ctx, notices)?,
        };
        ctx.xact.command_counter_increment()?;
        if next.is_some() {
            cur = next;
        }
    }
    Ok(cur)
}
