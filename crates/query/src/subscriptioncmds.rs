//! Subscriptions (src/backend/commands/subscriptioncmds.c,
//! catalog/pg_subscription.c, replication/libpqwalreceiver
//! `libpqrcv_check_conninfo`): CREATE/ALTER/DROP SUBSCRIPTION with their
//! option checks, ALTER ... RENAME / OWNER TO. The publisher is reached
//! through [`crate::walrcv`] (refreshing, creating, altering and dropping
//! slots); the server's logical replication workers do the rest. Rows are
//! written by `catalog::publication`.

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::basetype::{def_get_boolean, def_get_string};
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, DropPlan, NewSubscription, PG_SUBSCRIPTION, PgSubscription};
use errors::{Arg, PgError, Result, args, error, sqlstate};
use parser::ast::{
    self, AlterSubscriptionType as A, DefElem, Node, ObjectType, RoleSpecType, Stmt,
};
use storage::Oid;

const ROLE_PG_CREATE_SUBSCRIPTION: Oid = 6304;

const STREAM_OFF: u8 = b'f';
const STREAM_ON: u8 = b't';
const STREAM_PARALLEL: u8 = b'p';
const TWOPHASE_DISABLED: u8 = b'd';
const TWOPHASE_PENDING: u8 = b'p';
const TWOPHASE_ENABLED: u8 = b'e';

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateSubscription(_) | Stmt::AlterSubscription(_) | Stmt::DropSubscription(_) => {
            true
        }
        Stmt::Rename(r) => r.rename_type == ObjectType::Subscription,
        Stmt::AlterOwner(a) => a.object_type == ObjectType::Subscription,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateSubscription(_) => "CREATE SUBSCRIPTION",
        Stmt::DropSubscription(_) => "DROP SUBSCRIPTION",
        _ => "ALTER SUBSCRIPTION",
    }
}

/// The `PreventInTransactionBlock` name of the subscription statements
/// that must run at top level outside a transaction block (the checks of
/// `CreateSubscription`, `AlterSubscription` and `DropSubscription` that
/// come before anything is changed).
pub(crate) fn top_level_only(stmt: &Stmt, cat: &CatalogSnapshot) -> Option<&'static str> {
    let flag = |opts: &[DefElem], name: &str| {
        opts.iter()
            .find(|d| d.defname == name)
            .map(|d| def_get_boolean(d).unwrap_or(true))
    };
    match stmt {
        Stmt::CreateSubscription(s) => {
            let connect = flag(&s.options, "connect").unwrap_or(true);
            let slot_none = (s.options.iter())
                .any(|d| d.defname == "slot_name" && def_get_string(d).is_ok_and(|v| v == "none"));
            let create = flag(&s.options, "create_slot");
            (connect && create != Some(false) && !slot_none)
                .then_some("CREATE SUBSCRIPTION ... WITH (create_slot = true)")
        }
        Stmt::DropSubscription(s) => cat
            .subscription_by_name(&s.subname)
            .filter(|sub| sub.subslotname.is_some())
            .map(|_| "DROP SUBSCRIPTION"),
        Stmt::AlterSubscription(s) => {
            let sub = cat.subscription_by_name(&s.subname)?;
            let copy_data = flag(&s.options, "copy_data").unwrap_or(true);
            let refresh = flag(&s.options, "refresh").unwrap_or(true);
            let tp = sub.subtwophasestate == TWOPHASE_ENABLED && copy_data;
            match s.kind {
                A::RefreshPublication => {
                    (sub.subenabled && !tp).then_some("ALTER SUBSCRIPTION ... REFRESH PUBLICATION")
                }
                A::SetPublication | A::AddPublication | A::DropPublication => {
                    (refresh && sub.subenabled && !tp).then_some("ALTER SUBSCRIPTION with refresh")
                }
                A::Options => {
                    let named = |n: &str| s.options.iter().any(|d| d.defname == n);
                    if !sub.subenabled && sub.subslotname.is_some() {
                        if named("two_phase") && flag(&s.options, "two_phase") == Some(false) {
                            return Some("ALTER SUBSCRIPTION ... SET (two_phase)");
                        }
                        if named("failover") {
                            return Some("ALTER SUBSCRIPTION ... SET (failover)");
                        }
                    }
                    None
                }
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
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
        Stmt::CreateSubscription(s) => Some(create_subscription(&cx, ctx, s, &mut notices)?),
        Stmt::AlterSubscription(s) => alter_subscription(&cx, ctx, s, &mut notices)?,
        Stmt::DropSubscription(s) => drop_subscription(&cx, ctx, s, &mut notices)?,
        Stmt::Rename(r) => Some(rename(&cx, ctx, r)?),
        Stmt::AlterOwner(a) => alter_owner(&cx, ctx, a, &mut notices)?,
        _ => unreachable!(),
    };
    ctx.xact.command_counter_increment()?;
    notices.extend(cx.warnings.take());
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

fn sub_missing(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "subscription \"%s\" does not exist", name
    )
}

fn warning(code: errors::SqlState, msg: &'static str, args: Vec<Arg>) -> PgError {
    PgError::new(errors::Severity::Warning, code, msg, args)
}

fn password_required_false() -> PgError {
    error!(
        sqlstate::INSUFFICIENT_PRIVILEGE,
        "password_required=false is superuser-only"
    )
    .hint(
        "Subscriptions with the password_required option set to false may only be created or modified by the superuser.",
        vec![],
    )
}

// --- options ---------------------------------------------------------------------------

const CONNECT: u32 = 0x1;
const ENABLED: u32 = 0x2;
const CREATE_SLOT: u32 = 0x4;
const SLOT_NAME: u32 = 0x8;
const COPY_DATA: u32 = 0x10;
const SYNCHRONOUS_COMMIT: u32 = 0x20;
const REFRESH: u32 = 0x40;
const BINARY: u32 = 0x80;
const STREAMING: u32 = 0x100;
const TWOPHASE_COMMIT: u32 = 0x200;
const DISABLE_ON_ERR: u32 = 0x400;
const PASSWORD_REQUIRED: u32 = 0x800;
const RUN_AS_OWNER: u32 = 0x1000;
const FAILOVER: u32 = 0x2000;
const RETAIN_DEAD_TUPLES: u32 = 0x4000;
const MAX_RETENTION_DURATION: u32 = 0x8000;
const WAL_RECEIVER_TIMEOUT: u32 = 0x10000;
const LSN: u32 = 0x20000;
const ORIGIN: u32 = 0x40000;

#[derive(Default)]
struct SubOpts {
    specified: u32,
    slot_name: Option<String>,
    synchronous_commit: Option<String>,
    connect: bool,
    enabled: bool,
    create_slot: bool,
    copy_data: bool,
    refresh: bool,
    binary: bool,
    streaming: u8,
    twophase: bool,
    disableonerr: bool,
    passwordrequired: bool,
    runasowner: bool,
    failover: bool,
    retaindeadtuples: bool,
    maxretention: i32,
    origin: String,
    lsn: u64,
    wal_receiver_timeout: Option<String>,
}

impl SubOpts {
    fn is(&self, bit: u32) -> bool {
        self.specified & bit != 0
    }
}

/// `ReplicationSlotValidateName`.
fn validate_slot_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "replication slot name \"%s\" is too short", name
        ));
    }
    if name.len() >= 64 {
        return Err(error!(
            sqlstate::NAME_TOO_LONG,
            "replication slot name \"%s\" is too long", name
        ));
    }
    if !name
        .bytes()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "replication slot name \"%s\" contains invalid character", name
        )
        .hint(
            "Replication slot names may only contain lower case letters, numbers, and the underscore character.",
            vec![],
        ));
    }
    if name == "pg_conflict_detection" {
        return Err(error!(
            sqlstate::RESERVED_NAME,
            "replication slot name \"%s\" is reserved", name
        )
        .hint(
            "The name \"%s\" is reserved for the conflict detection slot.",
            args!["pg_conflict_detection"],
        ));
    }
    Ok(())
}

/// `defGetStreamingMode`.
fn def_get_streaming(d: &DefElem) -> Result<u8> {
    let bad = || {
        error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value or \"parallel\"",
            d.defname.as_str()
        )
    };
    match &d.arg {
        None => Ok(STREAM_ON),
        Some(Node::Integer(0)) => Ok(STREAM_OFF),
        Some(Node::Integer(1)) => Ok(STREAM_ON),
        Some(Node::Integer(_)) => Err(bad()),
        _ => {
            let s = def_get_string(d)?;
            match s.to_ascii_lowercase().as_str() {
                "false" | "off" => Ok(STREAM_OFF),
                "true" | "on" => Ok(STREAM_ON),
                "parallel" => Ok(STREAM_PARALLEL),
                _ => Err(bad()),
            }
        }
    }
}

/// `defGetInt32`.
fn def_get_int32(d: &DefElem) -> Result<i32> {
    match &d.arg {
        None => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a parameter",
            d.defname.as_str()
        )),
        Some(Node::Integer(i)) => Ok(*i),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires an integer value",
            d.defname.as_str()
        )),
    }
}

/// `set_config_option(name, value, PGC_BACKEND, PGC_S_TEST, ...)`: is the
/// value valid for the parameter?
fn test_guc(ctx: &QueryCtx, name: &str, value: &str) -> Result<()> {
    use guc::{Action, Context, Source};
    ctx.guc
        .guc()
        .set_ext(
            name,
            Some(value),
            Context::Backend,
            Source::Test,
            Action::Set,
            false,
            None,
            false,
        )
        .map(drop)
}

/// `parse_subscription_options`.
fn parse_options(cx: &Cx, ctx: &QueryCtx, options: &[DefElem], supported: u32) -> Result<SubOpts> {
    let sup = |b: u32| supported & b != 0;
    let mut o = SubOpts {
        connect: sup(CONNECT),
        enabled: sup(ENABLED),
        create_slot: sup(CREATE_SLOT),
        copy_data: sup(COPY_DATA),
        refresh: sup(REFRESH),
        streaming: if sup(STREAMING) { STREAM_PARALLEL } else { 0 },
        passwordrequired: sup(PASSWORD_REQUIRED),
        origin: if sup(ORIGIN) {
            "any".into()
        } else {
            String::new()
        },
        ..SubOpts::default()
    };
    for d in options {
        let name = d.defname.as_str();
        let bit = match name {
            "connect" => CONNECT,
            "enabled" => ENABLED,
            "create_slot" => CREATE_SLOT,
            "slot_name" => SLOT_NAME,
            "copy_data" => COPY_DATA,
            "synchronous_commit" => SYNCHRONOUS_COMMIT,
            "refresh" => REFRESH,
            "binary" => BINARY,
            "streaming" => STREAMING,
            "two_phase" => TWOPHASE_COMMIT,
            "disable_on_error" => DISABLE_ON_ERR,
            "password_required" => PASSWORD_REQUIRED,
            "run_as_owner" => RUN_AS_OWNER,
            "failover" => FAILOVER,
            "retain_dead_tuples" => RETAIN_DEAD_TUPLES,
            "max_retention_duration" => MAX_RETENTION_DURATION,
            "origin" => ORIGIN,
            "lsn" => LSN,
            "wal_receiver_timeout" => WAL_RECEIVER_TIMEOUT,
            _ => 0,
        };
        if bit == 0 || !sup(bit) {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "unrecognized subscription parameter: \"%s\"", name
            ));
        }
        if o.is(bit) {
            return Err(cx.pos(
                error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
                d.location,
            ));
        }
        match bit {
            CONNECT => o.connect = def_get_boolean(d)?,
            ENABLED => o.enabled = def_get_boolean(d)?,
            CREATE_SLOT => o.create_slot = def_get_boolean(d)?,
            SLOT_NAME => {
                let s = def_get_string(d)?;
                if s == "none" {
                    o.slot_name = None;
                } else {
                    validate_slot_name(&s)?;
                    o.slot_name = Some(s);
                }
            }
            COPY_DATA => o.copy_data = def_get_boolean(d)?,
            SYNCHRONOUS_COMMIT => {
                let s = def_get_string(d)?;
                test_guc(ctx, "synchronous_commit", &s)?;
                o.synchronous_commit = Some(s);
            }
            REFRESH => o.refresh = def_get_boolean(d)?,
            BINARY => o.binary = def_get_boolean(d)?,
            STREAMING => o.streaming = def_get_streaming(d)?,
            TWOPHASE_COMMIT => o.twophase = def_get_boolean(d)?,
            DISABLE_ON_ERR => o.disableonerr = def_get_boolean(d)?,
            PASSWORD_REQUIRED => o.passwordrequired = def_get_boolean(d)?,
            RUN_AS_OWNER => o.runasowner = def_get_boolean(d)?,
            FAILOVER => o.failover = def_get_boolean(d)?,
            RETAIN_DEAD_TUPLES => o.retaindeadtuples = def_get_boolean(d)?,
            MAX_RETENTION_DURATION => {
                o.maxretention = def_get_int32(d)?;
                if o.maxretention < 0 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "option \"%s\" cannot be negative", "max_retention_duration"
                    ));
                }
            }
            ORIGIN => {
                let s = def_get_string(d)?;
                if !s.eq_ignore_ascii_case("none") && !s.eq_ignore_ascii_case("any") {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unrecognized origin value: \"%s\"",
                        s.as_str()
                    ));
                }
                o.origin = s;
            }
            LSN => {
                let s = def_get_string(d)?;
                o.lsn = if s == "none" {
                    0
                } else {
                    let l = types::pg_lsn::pg_lsn_in(&s)?;
                    if l == 0 {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "invalid WAL location (LSN): %s",
                            s.as_str()
                        ));
                    }
                    l
                };
            }
            WAL_RECEIVER_TIMEOUT => {
                let s = def_get_string(d)?;
                // -1 is allowed for the option, but not for the GUC
                if s.trim().parse::<i64>() != Ok(-1) {
                    test_guc(ctx, "wal_receiver_timeout", &s)?;
                }
                o.wal_receiver_timeout = Some(s);
            }
            _ => unreachable!(),
        }
        o.specified |= bit;
    }
    if !o.connect && sup(CONNECT) {
        let mutually = |a: &'static str, b: &'static str| {
            error!(
                sqlstate::SYNTAX_ERROR,
                "%s and %s are mutually exclusive options", a, b
            )
        };
        if o.enabled && o.is(ENABLED) {
            return Err(mutually("connect = false", "enabled = true"));
        }
        if o.create_slot && o.is(CREATE_SLOT) {
            return Err(mutually("connect = false", "create_slot = true"));
        }
        if o.copy_data && o.is(COPY_DATA) {
            return Err(mutually("connect = false", "copy_data = true"));
        }
        o.enabled = false;
        o.create_slot = false;
        o.copy_data = false;
    }
    if o.slot_name.is_none() && o.is(SLOT_NAME) {
        let mutually = |a: &'static str, b: &'static str| {
            error!(
                sqlstate::SYNTAX_ERROR,
                "%s and %s are mutually exclusive options", a, b
            )
        };
        let must = |a: &'static str, b: &'static str| {
            error!(
                sqlstate::SYNTAX_ERROR,
                "subscription with %s must also set %s", a, b
            )
        };
        if o.enabled {
            return Err(if o.is(ENABLED) {
                mutually("slot_name = NONE", "enabled = true")
            } else {
                must("slot_name = NONE", "enabled = false")
            });
        }
        if o.create_slot {
            return Err(if o.is(CREATE_SLOT) {
                mutually("slot_name = NONE", "create_slot = true")
            } else {
                must("slot_name = NONE", "create_slot = false")
            });
        }
    }
    Ok(o)
}

// --- connection strings --------------------------------------------------------------------

/// `PQconninfoParse`: the `keyword = value` pairs, or libpq's error message.
fn conninfo_parse(s: &str) -> std::result::Result<Vec<(String, String)>, String> {
    pgclient::conninfo::parse(s)
}

/// `libpqrcv_check_conninfo`.
fn check_conninfo(conninfo: &str, must_use_password: bool) -> Result<()> {
    let opts = conninfo_parse(conninfo).map_err(|e| {
        error!(
            sqlstate::SYNTAX_ERROR,
            "invalid connection string syntax: %s",
            e.as_str()
        )
    })?;
    if must_use_password && !opts.iter().any(|(k, v)| k == "password" && !v.is_empty()) {
        return Err(error!(
            sqlstate::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED,
            "password is required"
        )
        .detail(
            "Non-superusers must provide a password in the connection string.",
            vec![],
        ));
    }
    Ok(())
}

/// `walrcv_connect`: the connection, or libpq's error message (`Err`
/// inside).
fn walrcv_connect(
    conninfo: &str,
    must_use_password: bool,
    appname: &str,
) -> Result<std::result::Result<pgclient::Conn, String>> {
    check_conninfo(conninfo, must_use_password)?;
    let opts = conninfo_parse(conninfo).unwrap_or_default();
    // libpqsrv_check_proxy_conninfo
    for (k, _) in &opts {
        if k.starts_with("oauth_") || k == "sslkeylogfile" {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to set connection option \"%s\"",
                k.as_str()
            ));
        }
    }
    let port = (opts.iter().rev().find(|(k, _)| k == "port")).map(|(_, v)| v.as_str());
    if let Some(p) = port
        && !p.is_empty()
        && !matches!(p.parse::<i32>(), Ok(1..=65535))
    {
        return Ok(Err(format!("invalid port number: \"{p}\"")));
    }
    crate::walrcv::connect(conninfo, appname, must_use_password)
}

/// [`walrcv_connect`] or `ereport(ERROR, ... could not connect to the
/// publisher ...)`.
fn publisher(sub: &str, conninfo: &str, must_use_password: bool) -> Result<pgclient::Conn> {
    match walrcv_connect(conninfo, must_use_password, sub)? {
        Ok(c) => Ok(c),
        Err(msg) => Err(error!(
            sqlstate::CONNECTION_FAILURE,
            "subscription \"%s\" could not connect to the publisher: %s",
            sub,
            msg.as_str()
        )),
    }
}

/// The local table a published one is replicated into
/// (`RangeVarGetRelid` + `CheckSubscriptionTargetRel`).
fn target_rel(cat: &CatalogSnapshot, nsp: &str, rel: &str, remote: u8) -> Result<Oid> {
    let r = (cat.namespace_by_name(nsp)).and_then(|n| cat.rel_by_name(rel, n.oid));
    let Some(r) = r else {
        return Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "relation \"%s.%s\" does not exist", nsp, rel
        ));
    };
    if !matches!(r.relkind, b'r' | b'p' | b'S') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot use relation \"%s.%s\" as logical replication target", nsp, rel
        ));
    }
    if (r.relkind == b'S') != (remote == b'S') {
        let kind = |k| if k == b'S' { "sequence" } else { "table" };
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "relation \"%s.%s\" type mismatch: source \"%s\", target \"%s\"",
            nsp,
            rel,
            kind(remote),
            kind(r.relkind)
        ));
    }
    Ok(r.oid)
}

/// `check_publications_origin_tables`: a warning when tables `pubs`
/// publish are written by subscriptions on the publisher too (copying them
/// with origin = none, or retain_dead_tuples with origin = any); `local`
/// are tables the subscription already has, not checked for the copy.
fn check_origin_tables(
    conn: &mut pgclient::Conn,
    pubs: &[String],
    (copydata, rdt, origin): (bool, bool, &str),
    local: &[(String, String)],
    subname: &str,
) -> Result<Option<PgError>> {
    use crate::walrcv::quote_literal;
    let none = origin.eq_ignore_ascii_case("none");
    let (check_rdt, check_sync) = (rdt && !none, copydata && none);
    if !check_rdt && !check_sync {
        return Ok(None);
    }
    let mut sql = format!(
        "SELECT DISTINCT P.pubname AS pubname\nFROM pg_publication P,\n     LATERAL pg_get_publication_tables(P.pubname) GPT\n     JOIN pg_subscription_rel PS ON (GPT.relid = PS.srrelid OR     GPT.relid IN (SELECT relid FROM pg_partition_ancestors(PS.srrelid) UNION                   SELECT relid FROM pg_partition_tree(PS.srrelid))),\n     pg_class C JOIN pg_namespace N ON (N.oid = C.relnamespace)\nWHERE C.oid = GPT.relid AND P.pubname IN ({})\n",
        crate::walrcv::pub_literals(pubs)
    );
    for (nsp, rel) in local.iter().filter(|_| check_sync) {
        sql += &format!(
            "AND NOT (N.nspname = {} AND C.relname = {})\n",
            quote_literal(nsp),
            quote_literal(rel)
        );
    }
    let r = crate::walrcv::exec(conn, &sql).map_err(|e| {
        error!(
            sqlstate::CONNECTION_FAILURE,
            "could not receive list of replicated tables from the publisher: %s",
            e.as_str()
        )
    })?;
    let mut list: Vec<String> = Vec::new();
    for p in (0..r.rows.len()).filter_map(|i| r.value(i, 0)) {
        let p = format!("\"{p}\"");
        if !list.contains(&p) {
            list.push(p);
        }
    }
    if list.is_empty() {
        return Ok(None);
    }
    let mut w = if check_sync {
        warning(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "subscription \"%s\" requested copy_data with origin = NONE but might copy data that had a different origin",
            args![subname],
        )
        .hint(
            "Verify that initial data copied from the publisher tables did not come from other origins.",
            vec![],
        )
    } else {
        warning(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "subscription \"%s\" enabled retain_dead_tuples but might not reliably detect conflicts for changes from different origins",
            args![subname],
        )
        .hint("Consider using origin = NONE or disabling retain_dead_tuples.", vec![])
    };
    w.detail = Some(errors::Msg::plural(
        "The subscription subscribes to a publication (%s) that contains tables that are written to by other subscriptions.",
        "The subscription subscribes to publications (%s) that contain tables that are written to by other subscriptions.",
        list.len() as u64,
        args![list.join(", ")],
    ));
    Ok(Some(w))
}

/// The (schema, name) of the tables subscription `subid` has.
fn sub_tables(snap: &CatalogSnapshot, subid: Oid) -> Vec<(String, String)> {
    (snap.rows.subscription_rel.iter())
        .filter(|r| r.srsubid == subid)
        .filter_map(|r| {
            let c = snap.rel(r.srrelid)?;
            Some((
                snap.namespace(c.relnamespace)?.nspname.clone(),
                c.relname.clone(),
            ))
        })
        .collect()
}

/// `AlterSubscription_refresh` (and CREATE's table list): new published
/// tables get a state (`i` to copy, else `r`), ones no longer published
/// lose theirs.
fn refresh(
    x: &storage::Transaction,
    mut snap: CatalogSnapshot,
    subid: Oid,
    pubs: &[String],
    copy_data: bool,
    conn: &mut pgclient::Conn,
) -> Result<CatalogSnapshot> {
    let mut keep = Vec::new();
    let pubrels = crate::walrcv::fetch_relation_list(conn, pubs)?;
    // Allow a test to drop a subscribed relation before the origin check.
    storage::injection_point!(x, "subscription-refresh-before-origin-check")?;
    for (nsp, rel, kind) in pubrels {
        let relid = target_rel(&snap, &nsp, &rel, kind)?;
        keep.push(relid);
        let have =
            (snap.rows.subscription_rel.iter()).any(|r| r.srsubid == subid && r.srrelid == relid);
        if !have {
            let state = if copy_data { b'i' } else { b'r' };
            snap = snap.sub_rel_set(x, subid, relid, state, None)?;
        }
    }
    let gone: Vec<(Oid, u8)> = (snap.rows.subscription_rel.iter())
        .filter(|r| r.srsubid == subid && !keep.contains(&r.srrelid))
        .map(|r| (r.srrelid, r.srsubstate))
        .collect();
    let mut slots = Vec::new();
    for &(relid, state) in &gone {
        // a removed table's sync stops, its origin and slot go
        if state != b'r' && !is_sequence(&snap, relid) {
            (x.cluster().repworkers).stop_tablesync(
                subid,
                relid,
                std::time::Duration::from_secs(60),
            );
            let origin = format!("pg_{subid}_{relid}");
            crate::exec::originfuncs::drop_by_name(&snap, x, &origin, true, false)?;
            if state != b's' {
                let sysid = x.cluster().control.system_identifier;
                slots.push(crate::walrcv::tablesync_slot_name(subid, relid, sysid));
            }
        }
        snap = snap.sub_rel_delete(x, subid, relid)?;
    }
    for s in slots {
        x.notice(crate::walrcv::drop_slot_at_pub(conn, &s, true)?);
    }
    Ok(snap)
}

fn is_sequence(cat: &CatalogSnapshot, relid: Oid) -> bool {
    cat.rel(relid).is_some_and(|r| r.relkind == b'S')
}

/// `CheckPubDeadTupleRetention`.
fn check_pub_dead_tuple_retention(conn: &mut pgclient::Conn) -> Result<()> {
    if conn.server_version() < 190000 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot enable retain_dead_tuples if the publisher is running a version earlier than PostgreSQL 19"
        ));
    }
    let r = crate::walrcv::exec(conn, "SELECT pg_is_in_recovery()").map_err(|e| {
        error!(
            sqlstate::CONNECTION_FAILURE,
            "could not obtain recovery progress from the publisher: %s",
            e.as_str()
        )
    })?;
    if r.value(0, 0) == Some("t") {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot enable retain_dead_tuples if the publisher is in recovery"
        ));
    }
    Ok(())
}

// --- foreign servers --------------------------------------------------------------------------

/// `GetUserMappingExtended`: whether a mapping exists (for the user or
/// PUBLIC); if not, `err` is the error or warning to raise.
fn user_mapping_missing(
    cat: &CatalogSnapshot,
    user: Oid,
    server: Oid,
    warn: bool,
) -> Option<PgError> {
    if cat.user_mapping(user, server).is_some() || cat.user_mapping(0, server).is_some() {
        return None;
    }
    let name = crate::foreigncmds::mapping_user_name(cat, user);
    let srv = cat.server_by_oid(server).map_or("", |s| s.srvname.as_str());
    Some(if warn {
        warning(
            sqlstate::UNDEFINED_OBJECT,
            "user mapping not found for user \"%s\", server \"%s\"",
            args![name, srv],
        )
    } else {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "user mapping not found for user \"%s\", server \"%s\"", name, srv
        )
    })
}

/// `ForeignServerConnectionString`.
fn server_connection_string(cat: &CatalogSnapshot, user: Oid, server: Oid) -> Result<String> {
    let srv = cat.server_by_oid(server).unwrap();
    let fdw = cat.fdw_by_oid(srv.srvfdw).unwrap();
    if fdw.fdwconnection == 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "foreign-data wrapper \"%s\" does not support subscription connections",
            fdw.fdwname.as_str()
        )
        .detail(
            "Foreign-data wrapper must be defined with CONNECTION specified.",
            vec![],
        ));
    }
    // the connection function: (user oid, server oid) returning text
    let f = cat.proc(fdw.fdwconnection).and_then(|p| {
        let l = p.probin.as_deref()?;
        crate::funccmds::ext_function(cat, l, &p.prosrc)
    });
    match f {
        Some(ext::Function::WithCx(f)) => {
            let args = [
                Some(ext::Datum::from_oid(user)),
                Some(ext::Datum::from_oid(server)),
            ];
            match ext::host::host_result(f(&CatalogCx(cat), &args))? {
                Some(d) => Ok(String::from_utf8_lossy(d.as_bytes()).into_owned()),
                None => Ok(String::new()),
            }
        }
        _ => Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "foreign-data wrapper connection functions are not supported yet"
        )),
    }
}

/// What a connection function sees without a session: the catalogs'
/// foreign servers and user mappings.
struct CatalogCx<'a>(&'a CatalogSnapshot);

impl ext::Cx for CatalogCx<'_> {
    fn guc(&self, _: &str) -> ext::Result<Option<String>> {
        Ok(None)
    }
    fn set_guc(&self, _: &str, _: &str) -> ext::Result<()> {
        Ok(())
    }
    fn notice(&self, _: ext::Error) {}
    fn foreign_server(&self, oid: Oid) -> ext::Result<Option<ext::fdw::Server>> {
        Ok(self.0.server_by_oid(oid).map(crate::fdw::api::server))
    }
    fn user_mapping_for(
        &self,
        user: Oid,
        server: Oid,
    ) -> ext::Result<Option<ext::fdw::UserMapping>> {
        let um = (self.0.user_mapping(user, server)).or_else(|| self.0.user_mapping(0, server));
        Ok(um.map(crate::fdw::api::user_mapping))
    }
    fn role_name(&self, role: Oid) -> Option<String> {
        self.0.authid(role).map(|_| self.0.role_name(role))
    }
}

/// `SubscriptionConninfo`.
pub fn subscription_conninfo(cat: &CatalogSnapshot, sub: &PgSubscription) -> Result<String> {
    if sub.subserver != 0 {
        let srv = cat.server_by_oid(sub.subserver).unwrap();
        if !cat.is_superuser(sub.subowner)
            && !cat.object_aclcheck(
                catalog::PG_FOREIGN_SERVER_RELID,
                sub.subserver,
                sub.subowner,
                catalog::ACL_USAGE,
            )
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "subscription owner \"%s\" does not have permission on foreign server \"%s\"",
                cat.role_name(sub.subowner),
                srv.srvname.as_str()
            ));
        }
        server_connection_string(cat, sub.subowner, sub.subserver)
    } else {
        Ok(sub.subconninfo.clone().unwrap_or_default())
    }
}

fn server_usage(cat: &CatalogSnapshot, role: Oid, server: Oid) -> bool {
    cat.is_superuser(role)
        || cat.object_aclcheck(
            catalog::PG_FOREIGN_SERVER_RELID,
            server,
            role,
            catalog::ACL_USAGE,
        )
}

// --- misc checks ------------------------------------------------------------------------------

/// `check_duplicates_in_publist`.
fn check_duplicates(list: &[String]) -> Result<()> {
    for (i, n) in list.iter().enumerate() {
        if list[..i].contains(n) {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "publication name \"%s\" used more than once",
                n.as_str()
            ));
        }
    }
    Ok(())
}

/// `merge_publications`.
fn merge_publications(
    old: &[String],
    new: &[String],
    add: bool,
    subname: &str,
) -> Result<Vec<String>> {
    let mut old = old.to_vec();
    check_duplicates(new)?;
    for name in new {
        match old.iter().position(|p| p == name) {
            Some(i) => {
                if add {
                    return Err(error!(
                        sqlstate::DUPLICATE_OBJECT,
                        "publication \"%s\" is already in subscription \"%s\"",
                        name.as_str(),
                        subname
                    ));
                }
                old.remove(i);
            }
            None if add => old.push(name.clone()),
            None => {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "publication \"%s\" is not in subscription \"%s\"",
                    name.as_str(),
                    subname
                ));
            }
        }
    }
    if old.is_empty() {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "cannot drop all the publications from a subscription"
        ));
    }
    Ok(old)
}

/// `CheckSubDeadTupleRetention`.
#[allow(clippy::too_many_arguments)]
fn check_dead_tuple_retention(
    ctx: &QueryCtx,
    check_guc: bool,
    sub_disabled: bool,
    elevel_warning: bool,
    retain_dead_tuples: bool,
    retention_active: bool,
    max_retention_set: bool,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    if retain_dead_tuples {
        let g = ctx.guc.guc();
        if check_guc && g.enum_str("wal_level") == "minimal" {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "\"wal_level\" is insufficient to create the replication slot required by retain_dead_tuples"
            )
            .hint(
                "\"wal_level\" must be set to \"replica\" or \"logical\" at server start.",
                vec![],
            ));
        }
        if check_guc && !g.bool("track_commit_timestamp") {
            notices.push(
                warning(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "commit timestamp and origin data required for detecting conflicts won't be retained",
                    vec![],
                )
                .hint("Consider setting \"%s\" to true.", args!["track_commit_timestamp"]),
            );
        }
        if sub_disabled && retention_active {
            let e = PgError::new(
                if elevel_warning {
                    errors::Severity::Warning
                } else {
                    errors::Severity::Notice
                },
                sqlstate::INVALID_PARAMETER_VALUE,
                "deleted rows to detect conflicts would not be removed until the subscription is enabled",
                vec![],
            );
            notices.push(if elevel_warning {
                e.hint("Consider setting %s to false.", args!["retain_dead_tuples"])
            } else {
                e
            });
        }
    } else if max_retention_set {
        notices.push(PgError::new(
            errors::Severity::Notice,
            sqlstate::INVALID_PARAMETER_VALUE,
            "max_retention_duration is ineffective when retain_dead_tuples is disabled",
            vec![],
        ));
    }
    Ok(())
}

fn check_database_create(ctx: &QueryCtx, role: Oid) -> Result<()> {
    let cat = ctx.catalog;
    if cat.is_superuser(role)
        || cat.object_aclcheck(
            catalog::PG_DATABASE_RELID,
            cat.db.oid,
            role,
            catalog::ACL_CREATE,
        )
    {
        return Ok(());
    }
    let name = cat.database(cat.db.oid).map_or("", |d| d.datname.as_str());
    Err(crate::aclchk::aclcheck_error(ObjectType::Database, name))
}

// --- CREATE SUBSCRIPTION ---------------------------------------------------------------------------

fn create_subscription(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateSubscriptionStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let owner = ctx.role;
    let mut o = parse_options(
        cx,
        ctx,
        &s.options,
        CONNECT
            | ENABLED
            | CREATE_SLOT
            | SLOT_NAME
            | COPY_DATA
            | SYNCHRONOUS_COMMIT
            | BINARY
            | STREAMING
            | TWOPHASE_COMMIT
            | DISABLE_ON_ERR
            | PASSWORD_REQUIRED
            | RUN_AS_OWNER
            | FAILOVER
            | RETAIN_DEAD_TUPLES
            | MAX_RETENTION_DURATION
            | WAL_RECEIVER_TIMEOUT
            | ORIGIN,
    )?;
    if !cat.has_privs_of_role(owner, ROLE_PG_CREATE_SUBSCRIPTION) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to create subscription"
        )
        .detail(
            "Only roles with privileges of the \"%s\" role may create subscriptions.",
            args!["pg_create_subscription"],
        ));
    }
    check_database_create(ctx, owner)?;
    if !o.passwordrequired && !cat.is_superuser(owner) {
        return Err(password_required_false());
    }
    if cat.subscription_by_name(&s.subname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "subscription \"%s\" already exists",
            s.subname.as_str()
        ));
    }
    check_dead_tuple_retention(
        ctx,
        true,
        !o.enabled,
        true,
        o.retaindeadtuples,
        o.retaindeadtuples,
        o.maxretention > 0,
        notices,
    )?;
    if !o.is(SLOT_NAME) && o.slot_name.is_none() {
        o.slot_name = Some(s.subname.clone());
    }
    let sync_commit = o.synchronous_commit.take().unwrap_or_else(|| "off".into());
    let rcv_timeout = o.wal_receiver_timeout.take().unwrap_or_else(|| "-1".into());
    let mut serverid = 0;
    let conninfo;
    if let Some(name) = &s.servername {
        let Some(server) = cat.server_by_name(name) else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "server \"%s\" does not exist",
                name.as_str()
            ));
        };
        serverid = server.oid;
        if !server_usage(cat, owner, serverid) {
            return Err(crate::aclchk::aclcheck_error(
                ObjectType::ForeignServer,
                &server.srvname,
            ));
        }
        if let Some(w) = user_mapping_missing(cat, owner, serverid, true) {
            ctx.session.notices.borrow_mut().push(w);
        }
        if o.connect {
            let c = server_connection_string(cat, owner, serverid)?;
            check_conninfo(&c, o.passwordrequired && !ctx.superuser)?;
            conninfo = Some(c);
        } else {
            let fdw = cat.fdw_by_oid(server.srvfdw).unwrap();
            if fdw.fdwconnection == 0 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "foreign-data wrapper \"%s\" does not support subscription connections",
                    fdw.fdwname.as_str()
                )
                .detail(
                    "Foreign-data wrapper must be defined with CONNECTION specified.",
                    vec![],
                ));
            }
            conninfo = None;
        }
    } else {
        let c = s.conninfo.clone().unwrap_or_default();
        check_conninfo(&c, o.passwordrequired && !ctx.superuser)?;
        conninfo = Some(c);
    }
    check_duplicates(&s.publication)?;
    let new = NewSubscription {
        name: s.subname.clone(),
        owner,
        enabled: o.enabled,
        binary: o.binary,
        stream: o.streaming,
        two_phase: if o.twophase {
            TWOPHASE_PENDING
        } else {
            TWOPHASE_DISABLED
        },
        disable_on_err: o.disableonerr,
        password_required: o.passwordrequired,
        run_as_owner: o.runasowner,
        failover: o.failover,
        retain_dead_tuples: o.retaindeadtuples,
        max_retention: o.maxretention,
        server: serverid,
        conninfo: if s.servername.is_some() {
            None
        } else {
            s.conninfo.clone()
        },
        slot_name: o.slot_name.clone(),
        sync_commit,
        wal_rcv_timeout: rcv_timeout,
        publications: s.publication.clone(),
        origin: o.origin.clone(),
    };
    let (subid, mut snap) = cat.sub_insert(ctx.xact, &new)?;
    // matches src/backend/commands/subscriptioncmds.c CreateSubscription
    if o.enabled || o.retaindeadtuples {
        ctx.xact.launcher_wakeup_at_commit();
    }
    // ReplicationOriginNameForLogicalRep
    crate::exec::originfuncs::create(&snap, ctx.xact, &format!("pg_{subid}"))?;
    if let Some(h) = &ctx.session.stats_hub {
        h.create_sub(subid, true);
    }
    if o.connect {
        let c = conninfo.unwrap();
        let mut conn = publisher(
            &s.subname,
            &c,
            o.passwordrequired && !cat.is_superuser(owner),
        )?;
        notices.extend(crate::walrcv::check_publications(
            &mut conn,
            &s.publication,
        )?);
        notices.extend(check_origin_tables(
            &mut conn,
            &s.publication,
            (o.copy_data, o.retaindeadtuples, &o.origin),
            &[],
            &s.subname,
        )?);
        if o.retaindeadtuples {
            check_pub_dead_tuple_retention(&mut conn)?;
        }
        snap = refresh(
            ctx.xact,
            snap,
            subid,
            &s.publication,
            o.copy_data,
            &mut conn,
        )?;
        if o.create_slot {
            let slot = o.slot_name.clone().unwrap_or_default();
            // two_phase is on at once when no table needs syncing first
            let twophase = o.twophase
                && !o.copy_data
                && (snap.rows.subscription_rel.iter())
                    .any(|r| r.srsubid == subid && !is_sequence(&snap, r.srrelid));
            crate::walrcv::create_slot(&mut conn, &slot, false, (twophase, o.failover), "nothing")
                .map_err(|e| {
                    error!(
                        sqlstate::PROTOCOL_VIOLATION,
                        "could not create replication slot \"%s\": %s",
                        slot.as_str(),
                        e.as_str()
                    )
                })?;
            if twophase {
                snap = snap.sub_update(ctx.xact, subid, |e| {
                    e.char("subtwophasestate", TWOPHASE_ENABLED)
                })?;
            }
            notices.push(PgError::new(
                errors::Severity::Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "created replication slot \"%s\" on publisher",
                args![slot.as_str()],
            ));
        }
        return Ok(snap);
    }
    notices.push(
        warning(
            sqlstate::WARNING,
            "subscription was created, but is not connected",
            vec![],
        )
        .hint(
            "To initiate replication, you must manually create the replication slot, enable the subscription, and alter the subscription to refresh publications.",
            vec![],
        ),
    );
    Ok(snap)
}

// --- ALTER SUBSCRIPTION --------------------------------------------------------------------------------

/// `CheckAlterSubOption` (the slot update needs a connection, which this
/// build can't make: those options fail after the checks).
fn check_alter_sub_option(
    sub: &PgSubscription,
    option: &str,
    slot_needs_update: bool,
) -> Result<()> {
    if sub.subenabled {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot set option \"%s\" for enabled subscription", option
        ));
    }
    if slot_needs_update && sub.subslotname.is_none() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot set option \"%s\" for a subscription that does not have a slot name", option
        ));
    }
    Ok(())
}

/// One column change of ALTER SUBSCRIPTION's update.
type Edit = Box<dyn Fn(&mut catalog::SubEd)>;

fn alter_subscription(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterSubscriptionStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let Some(sub) = cat.subscription_by_name(&s.subname) else {
        return Err(sub_missing(&s.subname));
    };
    let sub = sub.clone();
    if !crate::aclchk::owns(ctx, sub.subowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Subscription,
            &s.subname,
        ));
    }
    let supported = match s.kind {
        A::Options => {
            SLOT_NAME
                | SYNCHRONOUS_COMMIT
                | BINARY
                | STREAMING
                | TWOPHASE_COMMIT
                | DISABLE_ON_ERR
                | PASSWORD_REQUIRED
                | RUN_AS_OWNER
                | FAILOVER
                | RETAIN_DEAD_TUPLES
                | MAX_RETENTION_DURATION
                | WAL_RECEIVER_TIMEOUT
                | ORIGIN
        }
        A::Enabled => ENABLED,
        A::SetPublication | A::AddPublication | A::DropPublication => REFRESH | COPY_DATA,
        A::RefreshPublication => COPY_DATA,
        A::Skip => LSN,
        _ => 0,
    };
    let o = if supported != 0 {
        parse_options(cx, ctx, &s.options, supported)?
    } else {
        SubOpts::default()
    };
    // conninfo needed when refreshing
    let orig_conninfo_needed = match s.kind {
        A::RefreshPublication | A::RefreshSequences => true,
        A::SetPublication | A::AddPublication | A::DropPublication => o.refresh,
        A::Options => {
            (sub.subslotname.is_some()
                && (o.is(FAILOVER) || (o.is(TWOPHASE_COMMIT) && !o.twophase)))
                || (o.is(RETAIN_DEAD_TUPLES) && o.retaindeadtuples)
                || (o.is(ORIGIN) && {
                    let rdt = if o.is(RETAIN_DEAD_TUPLES) {
                        o.retaindeadtuples
                    } else {
                        sub.subretaindeadtuples
                    };
                    rdt && o.origin.eq_ignore_ascii_case("any")
                })
        }
        _ => false,
    };
    let orig_conninfo = if orig_conninfo_needed {
        Some(subscription_conninfo(cat, &sub)?)
    } else {
        None
    };
    let owner_super = cat.is_superuser(sub.subowner);
    if !sub.subpasswordrequired && !ctx.superuser {
        return Err(password_required_false());
    }
    let must_use_password = sub.subpasswordrequired && !owner_super;
    let id = sub.oid;
    // nobody else does anything with it meanwhile
    ctx.xact.lock_object(
        0,
        PG_SUBSCRIPTION,
        id,
        storage::lmgr::ACCESS_EXCLUSIVE,
        false,
    )?;
    let mut refresh_seqs = false;
    let mut new_conninfo: Option<String> = None;
    let mut check_pub_rdt = false;
    let mut update_slot = false;
    // AlterSubscription_refresh: (publications, copy_data, validate them)
    let mut do_refresh: Option<(Vec<String>, bool, Vec<String>)> = None;
    let mut retain_dead_tuples = sub.subretaindeadtuples;
    // the update, applied at the end
    let mut edits: Vec<Edit> = Vec::new();
    match s.kind {
        A::Options => {
            if o.is(SLOT_NAME) {
                if sub.subenabled && o.slot_name.is_none() {
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "cannot set %s for enabled subscription", "slot_name = NONE"
                    ));
                }
                let n = o.slot_name.clone();
                edits.push(Box::new(move |e| e.name("subslotname", n.as_deref())));
            }
            if let Some(v) = o.synchronous_commit.clone() {
                edits.push(Box::new(move |e| e.text("subsynccommit", Some(&v))));
            }
            if o.is(BINARY) {
                let v = o.binary;
                edits.push(Box::new(move |e| e.bool("subbinary", v)));
            }
            if o.is(STREAMING) {
                let v = o.streaming;
                edits.push(Box::new(move |e| e.char("substream", v)));
            }
            if o.is(DISABLE_ON_ERR) {
                let v = o.disableonerr;
                edits.push(Box::new(move |e| e.bool("subdisableonerr", v)));
            }
            if o.is(PASSWORD_REQUIRED) {
                if !o.passwordrequired && !ctx.superuser {
                    return Err(password_required_false());
                }
                let v = o.passwordrequired;
                edits.push(Box::new(move |e| e.bool("subpasswordrequired", v)));
            }
            if o.is(RUN_AS_OWNER) {
                let v = o.runasowner;
                edits.push(Box::new(move |e| e.bool("subrunasowner", v)));
            }
            if o.is(TWOPHASE_COMMIT) {
                update_slot |= !o.twophase;
                check_alter_sub_option(&sub, "two_phase", !o.twophase)?;
                if !o.twophase && o.is(SLOT_NAME) {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "\"slot_name\" and \"two_phase\" cannot be altered at the same time"
                    ));
                }
                if !(o.twophase && sub.subtwophasestate == TWOPHASE_ENABLED) {
                    let v = if o.twophase {
                        TWOPHASE_PENDING
                    } else {
                        TWOPHASE_DISABLED
                    };
                    edits.push(Box::new(move |e| e.char("subtwophasestate", v)));
                }
            }
            if o.is(FAILOVER) {
                update_slot = true;
                check_alter_sub_option(&sub, "failover", true)?;
                let v = o.failover;
                edits.push(Box::new(move |e| e.bool("subfailover", v)));
            }
            let mut retention_active = sub.subretentionactive;
            let mut max_retention = sub.submaxretention;
            if o.is(RETAIN_DEAD_TUPLES) {
                let v = o.retaindeadtuples;
                edits.push(Box::new(move |e| e.bool("subretaindeadtuples", v)));
                if v != sub.subretaindeadtuples {
                    edits.push(Box::new(move |e| e.bool("subretentionactive", v)));
                    retention_active = v;
                }
                check_alter_sub_option(&sub, "retain_dead_tuples", false)?;
                check_pub_rdt = v;
                retain_dead_tuples = v;
            }
            if o.is(MAX_RETENTION_DURATION) {
                let v = o.maxretention;
                edits.push(Box::new(move |e| e.int("submaxretention", v)));
                max_retention = v;
            }
            if o.is(RETAIN_DEAD_TUPLES) || o.is(MAX_RETENTION_DURATION) {
                check_dead_tuple_retention(
                    ctx,
                    true,
                    !sub.subenabled,
                    false,
                    retain_dead_tuples,
                    retention_active,
                    max_retention > 0,
                    notices,
                )?;
            }
            if o.is(ORIGIN) {
                let v = o.origin.clone();
                check_pub_rdt |= retain_dead_tuples && v.eq_ignore_ascii_case("any");
                edits.push(Box::new(move |e| e.text("suborigin", Some(&v))));
            }
            if let Some(v) = o.wal_receiver_timeout.clone() {
                edits.push(Box::new(move |e| e.text("subwalrcvtimeout", Some(&v))));
            }
        }
        A::Enabled => {
            if sub.subslotname.is_none() && o.enabled {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "cannot enable subscription that does not have a slot name"
                ));
            }
            check_dead_tuple_retention(
                ctx,
                o.enabled,
                !o.enabled,
                true,
                sub.subretaindeadtuples,
                sub.subretentionactive,
                false,
                notices,
            )?;
            let v = o.enabled;
            edits.push(Box::new(move |e| e.bool("subenabled", v)));
            if v {
                ctx.xact.launcher_wakeup_at_commit();
            }
        }
        A::Server => {
            let name = s.servername.clone().unwrap_or_default();
            let Some(server) = cat.server_by_name(&name) else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "server \"%s\" does not exist",
                    name.as_str()
                ));
            };
            if !server_usage(cat, sub.subowner, server.oid) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "subscription owner \"%s\" does not have permission on foreign server \"%s\"",
                    cat.role_name(sub.subowner),
                    server.srvname.as_str()
                ));
            }
            if let Some(w) = user_mapping_missing(cat, sub.subowner, server.oid, true) {
                notices.push(w);
            }
            let c = server_connection_string(cat, sub.subowner, server.oid)?;
            check_conninfo(&c, must_use_password)?;
            new_conninfo = Some(c);
            let srv = server.oid;
            let had_server = sub.subserver != 0;
            edits.push(Box::new(move |e| {
                e.oid("subserver", srv);
                if !had_server {
                    e.text("subconninfo", None);
                }
            }));
            cat.sub_set_server_dep(ctx.xact, id, srv)?;
            check_pub_rdt = sub.subretaindeadtuples;
        }
        A::Connection => {
            let c = s.conninfo.clone().unwrap_or_default();
            if sub.subserver != 0 {
                cat.sub_set_server_dep(ctx.xact, id, 0)?;
                edits.push(Box::new(|e| e.oid("subserver", 0)));
            }
            check_conninfo(&c, must_use_password)?;
            let v = c.clone();
            edits.push(Box::new(move |e| e.text("subconninfo", Some(&v))));
            new_conninfo = Some(c);
            check_pub_rdt = sub.subretaindeadtuples;
        }
        A::SetPublication | A::AddPublication | A::DropPublication => {
            let publist = match s.kind {
                A::SetPublication => {
                    check_duplicates(&s.publication)?;
                    s.publication.clone()
                }
                k => merge_publications(
                    &sub.subpublications,
                    &s.publication,
                    k == A::AddPublication,
                    &s.subname,
                )?,
            };
            let l = publist.clone();
            edits.push(Box::new(move |e| e.publications(&l)));
            if o.refresh {
                if !sub.subenabled {
                    let e = error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "ALTER SUBSCRIPTION with refresh is not allowed for disabled subscriptions"
                    );
                    return Err(match s.kind {
                        A::SetPublication => e.hint(
                            "Use ALTER SUBSCRIPTION ... SET PUBLICATION ... WITH (refresh = false).",
                            vec![],
                        ),
                        A::AddPublication => e.hint(
                            "Use %s instead.",
                            args!["ALTER SUBSCRIPTION ... ADD PUBLICATION ... WITH (refresh = false)"],
                        ),
                        _ => e.hint(
                            "Use %s instead.",
                            args!["ALTER SUBSCRIPTION ... DROP PUBLICATION ... WITH (refresh = false)"],
                        ),
                    });
                }
                if sub.subtwophasestate == TWOPHASE_ENABLED && o.copy_data {
                    let e = error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "ALTER SUBSCRIPTION with refresh and copy_data is not allowed when two_phase is enabled"
                    );
                    return Err(match s.kind {
                        A::SetPublication => e.hint(
                            "Use ALTER SUBSCRIPTION ... SET PUBLICATION with refresh = false, or with copy_data = false, or use DROP/CREATE SUBSCRIPTION.",
                            vec![],
                        ),
                        k => e.hint(
                            "Use %s with refresh = false, or with copy_data = false, or use DROP/CREATE SUBSCRIPTION.",
                            args![if k == A::AddPublication {
                                "ALTER SUBSCRIPTION ... ADD PUBLICATION"
                            } else {
                                "ALTER SUBSCRIPTION ... DROP PUBLICATION"
                            }],
                        ),
                    });
                }
                // only the publications the user named are validated
                let validate = match s.kind {
                    A::DropPublication => vec![],
                    _ => s.publication.clone(),
                };
                do_refresh = Some((publist.clone(), o.copy_data, validate));
            }
        }
        A::RefreshPublication => {
            if !sub.subenabled {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "%s is not allowed for disabled subscriptions",
                    "ALTER SUBSCRIPTION ... REFRESH PUBLICATION"
                ));
            }
            if sub.subtwophasestate == TWOPHASE_ENABLED && o.copy_data {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "ALTER SUBSCRIPTION ... REFRESH PUBLICATION with copy_data is not allowed when two_phase is enabled"
                )
                .hint(
                    "Use ALTER SUBSCRIPTION ... REFRESH PUBLICATION with copy_data = false, or use DROP/CREATE SUBSCRIPTION.",
                    vec![],
                ));
            }
            do_refresh = Some((sub.subpublications.clone(), o.copy_data, vec![]));
        }
        A::RefreshSequences => {
            if !sub.subenabled {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "%s is not allowed for disabled subscriptions",
                    "ALTER SUBSCRIPTION ... REFRESH SEQUENCES"
                ));
            }
            // AlterSubscription_refresh_seq: the publisher must be reached
            publisher(
                &sub.subname,
                orig_conninfo.as_deref().unwrap_or_default(),
                must_use_password,
            )?;
            refresh_seqs = true;
        }
        A::Skip => {
            let lsn = o.lsn;
            edits.push(Box::new(move |e| e.lsn(lsn)));
        }
    }
    let mut cur = cat.sub_update(ctx.xact, id, |e| {
        for f in &edits {
            f(e);
        }
    })?;
    if let Some((pubs, copy_data, validate)) = do_refresh {
        let c = orig_conninfo.as_deref().unwrap_or_default();
        let mut conn = publisher(&sub.subname, c, must_use_password)?;
        if !validate.is_empty() {
            notices.extend(crate::walrcv::check_publications(&mut conn, &validate)?);
        }
        notices.extend(check_origin_tables(
            &mut conn,
            &pubs,
            (
                copy_data,
                sub.subretaindeadtuples,
                sub.suborigin.as_deref().unwrap_or("any"),
            ),
            &sub_tables(&cur, id),
            &sub.subname,
        )?);
        cur = refresh(ctx.xact, cur, id, &pubs, copy_data, &mut conn)?;
    }
    if refresh_seqs {
        // a running sequencesync worker stops first (it could mark
        // sequences READY with values from before), then every sequence
        // goes back to INIT
        (ctx.xact.cluster().repworkers).stop_seqsync(id, std::time::Duration::from_secs(60));
        let seqs: Vec<Oid> = (cur.rows.subscription_rel.iter())
            .filter(|r| r.srsubid == id && is_sequence(&cur, r.srrelid))
            .map(|r| r.srrelid)
            .collect();
        for relid in seqs {
            cur = cur.sub_rel_set(ctx.xact, id, relid, b'i', None)?;
        }
    }
    // the connection for modifying the slot or checking the publisher
    if update_slot || check_pub_rdt {
        let c = new_conninfo
            .as_deref()
            .or(orig_conninfo.as_deref())
            .map(str::to_string)
            .map_or_else(|| subscription_conninfo(cat, &sub), Ok)?;
        let mut conn = publisher(&sub.subname, &c, must_use_password)?;
        if check_pub_rdt {
            if retain_dead_tuples {
                check_pub_dead_tuple_retention(&mut conn)?;
            }
            let origin = match o.is(ORIGIN) {
                true => o.origin.as_str(),
                false => sub.suborigin.as_deref().unwrap_or("any"),
            };
            let pubs = &sub.subpublications;
            let opts = (false, retain_dead_tuples, origin);
            notices.extend(check_origin_tables(
                &mut conn,
                pubs,
                opts,
                &[],
                &sub.subname,
            )?);
        }
        if update_slot && let Some(slot) = &sub.subslotname {
            // libpqrcv_alter_slot
            let mut opts = Vec::new();
            if o.is(FAILOVER) {
                opts.push(format!("FAILOVER {}", o.failover));
            }
            if o.is(TWOPHASE_COMMIT) && !o.twophase {
                opts.push("TWO_PHASE false".to_string());
            }
            let sql = format!(
                "ALTER_REPLICATION_SLOT {} ( {} )",
                crate::walrcv::quote_ident(slot),
                opts.join(", ")
            );
            crate::walrcv::exec(&mut conn, &sql).map_err(|e| {
                error!(
                    sqlstate::PROTOCOL_VIOLATION,
                    "could not alter replication slot \"%s\": %s",
                    slot.as_str(),
                    e.as_str()
                )
            })?;
        }
    }
    Ok(Some(cur))
}

// --- DROP, RENAME, OWNER ---------------------------------------------------------------------------------

fn drop_subscription(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropSubscriptionStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let Some(sub) = cat.subscription_by_name(&d.subname) else {
        if !d.missing_ok {
            return Err(sub_missing(&d.subname));
        }
        notices.push(PgError::new(
            errors::Severity::Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "subscription \"%s\" does not exist, skipping",
            args![d.subname.as_str()],
        ));
        return Ok(None);
    };
    if !crate::aclchk::owns(ctx, sub.subowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Subscription,
            &d.subname,
        ));
    }
    let must_use_password = !cat.is_superuser(sub.subowner) && sub.subpasswordrequired;
    // the workers stop first; the lock keeps the launcher from starting new
    // ones before this commits
    let x = ctx.xact;
    x.lock_object(
        0,
        PG_SUBSCRIPTION,
        sub.oid,
        storage::lmgr::ACCESS_EXCLUSIVE,
        false,
    )?;
    (x.cluster().repworkers).stop(sub.oid, std::time::Duration::from_secs(60));
    crate::exec::originfuncs::drop_by_name(cat, x, &format!("pg_{}", sub.oid), true, false)?;
    // ponytail: dropped at once, not at commit (a rolled-back DROP loses them)
    if let Some(h) = &ctx.session.stats_hub {
        h.create_sub(sub.oid, false);
    }
    // the tables not READY may have a tablesync origin and slot
    let rstates: Vec<(Oid, u8)> = (cat.rows.subscription_rel.iter())
        .filter(|r| r.srsubid == sub.oid && r.srsubstate != b'r' && !is_sequence(cat, r.srrelid))
        .map(|r| (r.srrelid, r.srsubstate))
        .collect();
    for (relid, _) in &rstates {
        crate::exec::originfuncs::drop_by_name(
            cat,
            x,
            &format!("pg_{}_{relid}", sub.oid),
            true,
            false,
        )?;
    }
    let plan = DropPlan {
        objects: vec![((PG_SUBSCRIPTION, sub.oid, 0), None, b'n')],
    };
    if sub.subslotname.is_none() && rstates.is_empty() {
        return Ok(Some(cat.drop_subscription(ctx.xact, &plan, sub.oid)?));
    }
    // construct_subserver_conninfo: a lost USAGE is reported as the error
    // of the connection, other failures are raised right away
    let conn = if sub.subserver != 0 && !server_usage(cat, sub.subowner, sub.subserver) {
        let srv = cat
            .server_by_oid(sub.subserver)
            .map_or("", |s| s.srvname.as_str());
        Err(format!(
            "subscription owner \"{}\" does not have permission on foreign server \"{}\"",
            cat.role_name(sub.subowner),
            srv
        ))
    } else {
        let c = if sub.subserver != 0 {
            server_connection_string(cat, sub.subowner, sub.subserver)?
        } else {
            sub.subconninfo.clone().unwrap_or_default()
        };
        walrcv_connect(&c, must_use_password, &d.subname)?
    };
    let mut conn = match (conn, &sub.subslotname) {
        (Ok(c), _) => c,
        // without a slot the tablesync slots are left to the user
        (Err(_), None) => return Ok(Some(cat.drop_subscription(ctx.xact, &plan, sub.oid)?)),
        (Err(err), Some(slot)) => {
            return Err(error!(
                sqlstate::CONNECTION_FAILURE,
                "could not connect to publisher when attempting to drop replication slot \"%s\": %s",
                slot.as_str(),
                err.as_str()
            )
            .hint(
                "Use %s to disable the subscription, and then use %s to disassociate it from the slot.",
                args![
                    "ALTER SUBSCRIPTION ... DISABLE",
                    "ALTER SUBSCRIPTION ... SET (slot_name = NONE)"
                ],
            ));
        }
    };
    // a SYNCDONE table's tablesync worker dropped its slot
    let sysid = x.cluster().control.system_identifier;
    for (relid, _) in rstates.iter().filter(|r| r.1 != b's') {
        let name = crate::walrcv::tablesync_slot_name(sub.oid, *relid, sysid);
        notices.push(crate::walrcv::drop_slot_at_pub(&mut conn, &name, true)?);
    }
    if let Some(slot) = &sub.subslotname {
        notices.push(crate::walrcv::drop_slot_at_pub(&mut conn, slot, false)?);
    }
    Ok(Some(cat.drop_subscription(ctx.xact, &plan, sub.oid)?))
}

fn node_name(n: &Option<Node>) -> &str {
    match n {
        Some(Node::String(s)) => s,
        _ => "",
    }
}

fn rename(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let name = node_name(&r.object);
    let Some(sub) = cat.subscription_by_name(name) else {
        return Err(sub_missing(name));
    };
    if !ctx.superuser {
        if !cat.has_privs_of_role(ctx.role, sub.subowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Subscription,
                name,
            ));
        }
        check_database_create(ctx, ctx.role)?;
        if !sub.subpasswordrequired {
            return Err(password_required_false());
        }
    }
    if cat.subscription_by_name(&r.newname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "subscription \"%s\" already exists",
            r.newname.as_str()
        ));
    }
    let id = sub.oid;
    let newname = r.newname.clone();
    cat.sub_update(ctx.xact, id, |e| e.rename(&newname))
}

/// `AlterSubscriptionOwner_internal`.
fn alter_owner(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterOwnerStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let name = node_name(&a.object);
    let Some(sub) = cat.subscription_by_name(name) else {
        return Err(sub_missing(name));
    };
    let new_owner = match a.newowner.roletype {
        RoleSpecType::CString | RoleSpecType::CurrentUser | RoleSpecType::SessionUser => {
            crate::tablecmds::role_oid(cat, ctx, &a.newowner)?
        }
        _ => crate::tablecmds::role_oid(cat, ctx, &a.newowner)?,
    };
    if sub.subowner == new_owner {
        return Ok(None);
    }
    if !crate::aclchk::owns(ctx, sub.subowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Subscription,
            name,
        ));
    }
    if !sub.subpasswordrequired && !ctx.superuser {
        return Err(password_required_false());
    }
    crate::foreigncmds::check_can_set_role(ctx, new_owner)?;
    check_database_create(ctx, ctx.role)?;
    if sub.subserver != 0
        && let Some(w) = user_mapping_missing(cat, new_owner, sub.subserver, true)
    {
        notices.push(w);
    }
    // the worker restarts with the new owner; the launcher starts it
    ctx.xact.launcher_wakeup_at_commit();
    Ok(Some(cat.pubsub_set_owner(
        ctx.xact,
        PG_SUBSCRIPTION,
        sub.oid,
        new_owner,
    )?))
}
