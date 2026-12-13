//! A subscription's connection to its publisher
//! (replication/libpqwalreceiver/libpqwalreceiver.c, logical side) and
//! the publisher queries of commands/subscriptioncmds.c
//! (`check_publications`, `fetch_relation_list`) and
//! replication/logical/tablesync.c (`fetch_remote_table_info`), on
//! `pgclient`. Errors are libpq's text (`Err(String)`) for the caller's
//! message.

use errors::{PgError, Result, error, report, sqlstate};
use pgclient::{Conn, PgResult};

pub fn quote_literal(s: &str) -> String {
    String::from_utf8_lossy(&types::quote_literal(s.as_bytes())).into_owned()
}

pub fn quote_ident(s: &str) -> String {
    String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned()
}

/// `quote_qualified_identifier`.
pub fn qualified(nsp: &str, rel: &str) -> String {
    format!("{}.{}", quote_ident(nsp), quote_ident(rel))
}

/// `GetPublicationsStr(..., quote_literal = true)`.
pub fn pub_literals(pubs: &[String]) -> String {
    (pubs.iter().map(|p| quote_literal(p)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `libpqrcv_connect(conninfo, replication = true, logical = true, ...)`:
/// `Err` holds libpq's message (or the password check's error).
pub fn connect(
    conninfo: &str,
    appname: &str,
    must_use_password: bool,
) -> Result<std::result::Result<Conn, String>> {
    let mut opts = match pgclient::conninfo::parse(conninfo) {
        Ok(o) => o,
        Err(e) => return Ok(Err(e)),
    };
    // libpqsrv_check_proxy_conninfo (be-fe-helpers.c
    // libpqsrv_is_valid_proxy_option: options writing local files or
    // bypassing authentication)
    if let Some((k, _)) =
        (opts.iter()).find(|(k, _)| k.starts_with("oauth_") || k == "sslkeylogfile")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to set connection option \"%s\"",
            k.as_str()
        ));
    }
    opts.insert(0, ("fallback_application_name".into(), appname.into()));
    opts.push(("replication".into(), "database".into()));
    // the conninfo's own options come first
    let given =
        (opts.iter().rev().find(|(k, _)| k == "options")).map_or(String::new(), |o| o.1.clone());
    opts.push((
        "options".into(),
        format!("{given} -c datestyle=ISO -c intervalstyle=postgres -c extra_float_digits=3"),
    ));
    opts.push(("client_encoding".into(), "UTF8".into()));
    let conn = match Conn::connect_opts(opts, &|_| None) {
        Ok(c) => c,
        Err(e) => return Ok(Err(e.trim_end().to_string())),
    };
    if must_use_password && !conn.used_password() {
        return Err(error!(
            sqlstate::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED,
            "password is required"
        )
        .detail(
            "Non-superuser cannot connect if the server does not request a password.",
            vec![],
        )
        .hint(
            "Target server's authentication method must be changed, or set password_required=false in the subscription parameters.",
            vec![],
        ));
    }
    // ALWAYS_SECURE_SEARCH_PATH_SQL on a connection that runs SQL queries
    let mut conn = conn;
    let r = conn.exec("SELECT pg_catalog.set_config('search_path', '', false);");
    if !r.ok() {
        // the %s argument of the caller's message, built like stock's psprintf(_(...))
        return Ok(Err(format!(
            "could not clear search path: {}",
            r.error_message().trim_end()
        )));
    }
    Ok(Ok(conn))
}

/// `walrcv_exec`: the result, or the error's message.
pub fn exec(conn: &mut Conn, sql: &str) -> std::result::Result<PgResult, String> {
    let r = conn.exec(sql);
    if r.ok() {
        Ok(r)
    } else {
        Err(r.error_message().trim_end().to_string())
    }
}

/// `ReplicationSlotNameForTablesync`.
pub fn tablesync_slot_name(subid: u32, relid: u32, sysid: u64) -> String {
    format!("pg_{subid}_sync_{relid}_{sysid}")
}

/// `ReplicationSlotDropAtPubNode`: the NOTICE of a dropped slot; a
/// missing one, if `missing_ok`, is only logged (the LOG returned).
pub fn drop_slot_at_pub(conn: &mut Conn, name: &str, missing_ok: bool) -> Result<PgError> {
    let r = conn.exec(&format!("DROP_REPLICATION_SLOT {} WAIT", quote_ident(name)));
    let err = r.error_message().trim_end().to_string();
    if r.ok() {
        Ok(report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "dropped replication slot \"%s\" on publisher",
            name
        ))
    } else if missing_ok && r.field(b'C').as_deref() == Some("42704") {
        Ok(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "could not drop replication slot \"%s\" on publisher: %s",
            name,
            err.as_str()
        ))
    } else {
        Err(error!(
            sqlstate::CONNECTION_FAILURE,
            "could not drop replication slot \"%s\" on publisher: %s",
            name,
            err.as_str()
        ))
    }
}

/// `check_publications`: a warning for publications the publisher lacks.
pub fn check_publications(conn: &mut Conn, pubs: &[String]) -> Result<Option<PgError>> {
    let sql = format!(
        "SELECT t.pubname FROM\n pg_catalog.pg_publication t WHERE\n t.pubname IN ({})",
        pub_literals(pubs)
    );
    let r = exec(conn, &sql).map_err(|e| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not receive list of publications from the publisher: %s",
            e.as_str()
        )
    })?;
    let have: Vec<&str> = (0..r.rows.len()).filter_map(|i| r.value(i, 0)).collect();
    let missing: Vec<String> = (pubs.iter())
        .filter(|p| !have.contains(&p.as_str()))
        .map(|p| format!("\"{p}\""))
        .collect();
    Ok(match missing.len() {
        0 => None,
        1 => Some(report!(
            Warning,
            sqlstate::UNDEFINED_OBJECT,
            "publication %s does not exist on the publisher",
            missing[0].as_str()
        )),
        _ => Some(report!(
            Warning,
            sqlstate::UNDEFINED_OBJECT,
            "publications %s do not exist on the publisher",
            missing.join(", ").as_str()
        )),
    })
}

/// `fetch_relation_list`: (schema, name, relkind) of the published
/// tables and sequences.
pub fn fetch_relation_list(conn: &mut Conn, pubs: &[String]) -> Result<Vec<(String, String, u8)>> {
    let p = pub_literals(pubs);
    let sql = format!(
        "SELECT DISTINCT n.nspname, c.relname, c.relkind, gpt.attrs\n   FROM pg_class c\n         JOIN pg_namespace n ON n.oid = c.relnamespace\n         JOIN ( SELECT (pg_get_publication_tables(VARIADIC array_agg(pubname::text))).*\n                FROM pg_publication\n                WHERE pubname IN ( {p} )) AS gpt\n             ON gpt.relid = c.oid\nUNION ALL\n  SELECT DISTINCT s.schemaname, s.sequencename, 'S'::\"char\" AS relkind, NULL::int2vector AS attrs\n  FROM pg_catalog.pg_publication_sequences s\n  WHERE s.pubname IN ( {p} )",
    );
    let r = exec(conn, &sql).map_err(|e| {
        error!(
            sqlstate::CONNECTION_FAILURE,
            "could not receive list of replicated tables from the publisher: %s",
            e.as_str()
        )
    })?;
    let mut out: Vec<(String, String, u8)> = Vec::new();
    for i in 0..r.rows.len() {
        let t = (
            r.value(i, 0).unwrap_or("").to_string(),
            r.value(i, 1).unwrap_or("").to_string(),
            r.value(i, 2).and_then(|k| k.bytes().next()).unwrap_or(b'r'),
        );
        if t.2 != b'S' && out.contains(&t) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot use different column lists for table \"%s.%s\" in different publications",
                t.0.as_str(),
                t.1.as_str()
            ));
        }
        out.push(t);
    }
    Ok(out)
}

/// `libpqrcv_create_slot` for pgoutput: the consistent point.
pub fn create_slot(
    conn: &mut Conn,
    name: &str,
    temporary: bool,
    (two_phase, failover): (bool, bool),
    snapshot: &str,
) -> std::result::Result<String, String> {
    let mut sql = format!("CREATE_REPLICATION_SLOT \"{name}\"");
    if temporary {
        sql.push_str(" TEMPORARY");
    }
    sql.push_str(" LOGICAL pgoutput (");
    if two_phase {
        sql.push_str("TWO_PHASE, ");
    }
    if failover {
        sql.push_str("FAILOVER, ");
    }
    sql.push_str(&format!("SNAPSHOT '{snapshot}')"));
    let r = exec(conn, &sql)?;
    Ok(r.value(0, 1).unwrap_or("").to_string())
}

/// What the initial copy of a published table needs from the publisher
/// (`LogicalRepRelation` of `fetch_remote_table_info` with its row
/// filters).
pub struct RemoteTable {
    pub relkind: u8,
    /// The published columns.
    pub cols: Vec<String>,
    /// The row filters to OR, if every publication has one.
    pub quals: Vec<String>,
    /// A published column is generated.
    pub gencols: bool,
}

/// `fetch_remote_table_info`.
pub fn fetch_remote_table_info(
    conn: &mut Conn,
    nsp: &str,
    rel: &str,
    pubs: &[String],
) -> Result<RemoteTable> {
    let fail = |e: String| {
        error!(
            sqlstate::CONNECTION_FAILURE,
            "could not fetch table info for table \"%s.%s\" from publisher: %s",
            nsp,
            rel,
            e.as_str()
        )
    };
    let r = exec(
        conn,
        &format!(
            "SELECT c.oid, c.relreplident, c.relkind  FROM pg_catalog.pg_class c  INNER JOIN pg_catalog.pg_namespace n        ON (c.relnamespace = n.oid) WHERE n.nspname = {}   AND c.relname = {}",
            quote_literal(nsp),
            quote_literal(rel)
        ),
    )
    .map_err(fail)?;
    if r.rows.is_empty() {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "table \"%s.%s\" not found on publisher", nsp, rel
        ));
    }
    let relid = r.value(0, 0).unwrap_or("0").to_string();
    let relkind = r.value(0, 2).map_or(b'r', |k| k.as_bytes()[0]);
    let lits = pub_literals(pubs);
    // the column list (all columns where a publication has none)
    let r = exec(
        conn,
        &format!(
            "SELECT DISTINCT  (CASE WHEN (array_length(gpt.attrs, 1) = c.relnatts)   THEN NULL ELSE gpt.attrs END)  FROM pg_publication p,  LATERAL pg_get_publication_tables(p.pubname) gpt,  pg_class c WHERE gpt.relid = {relid} AND c.oid = gpt.relid   AND p.pubname IN ( {lits} )"
        ),
    )
    .map_err(|e| {
        error!(
            sqlstate::CONNECTION_FAILURE,
            "could not fetch column list info for table \"%s.%s\" from publisher: %s",
            nsp,
            rel,
            e.as_str()
        )
    })?;
    if r.rows.len() > 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot use different column lists for table \"%s.%s\" in different publications",
            nsp,
            rel
        ));
    }
    let attrs: Option<Vec<String>> = (r.rows.len() == 1)
        .then(|| r.value(0, 0))
        .flatten()
        .map(|v| v.split_whitespace().map(str::to_string).collect());
    let r = exec(
        conn,
        &format!(
            "SELECT a.attnum,       a.attname,       a.attgenerated != '' FROM pg_catalog.pg_attribute a WHERE a.attnum > 0::pg_catalog.int2   AND NOT a.attisdropped   AND a.attrelid = {relid} ORDER BY a.attnum"
        ),
    )
    .map_err(fail)?;
    let rows: Vec<usize> = (0..r.rows.len())
        .filter(|&i| {
            attrs
                .as_ref()
                .is_none_or(|a| a.iter().any(|n| Some(n.as_str()) == r.value(i, 0)))
        })
        .collect();
    let gencols = rows.iter().any(|&i| r.value(i, 2) == Some("t"));
    let cols = (rows.iter())
        .filter_map(|&i| r.value(i, 1).map(str::to_string))
        .collect();
    let r = exec(
        conn,
        &format!(
            "SELECT DISTINCT pg_get_expr(gpt.qual, gpt.relid)  FROM pg_publication p,  LATERAL pg_get_publication_tables(p.pubname) gpt WHERE gpt.relid = {relid}   AND p.pubname IN ( {lits} )"
        ),
    )
    .map_err(|e| {
        error!(
            sqlstate::CONNECTION_FAILURE,
            "could not fetch table WHERE clause info for table \"%s.%s\" from publisher: %s",
            nsp,
            rel,
            e.as_str()
        )
    })?;
    let mut quals = Vec::new();
    for i in 0..r.rows.len() {
        match r.value(i, 0) {
            Some(q) => quals.push(q.to_string()),
            // a publication without a filter: every row
            None => {
                quals.clear();
                break;
            }
        }
    }
    Ok(RemoteTable {
        relkind,
        cols,
        quals,
        gencols,
    })
}
