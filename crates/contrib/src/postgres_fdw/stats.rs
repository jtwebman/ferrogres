//! `postgresImportForeignStatistics`: ANALYZE of a foreign table with
//! `import_stats` copies the remote table's `pg_class`/`pg_stats` rows
//! instead of sampling (matches contrib/postgres_fdw/postgres_fdw.c
//! postgresImportForeignStatistics, fetch_remote_statistics,
//! match_attrmap, import_fetched_statistics). The local side goes through
//! `pg_restore_attribute_stats`/`pg_restore_relation_stats`.

use super::{connection, deparse, option};
use ext::fdw::ForeignTable;
use ext::{Cx, Result, report, sqlstate};

/// pg_stats columns fetched, after `attname` (the restore functions'
/// argument names, and their types).
const ATT_STATS: [(&str, &str); 13] = [
    ("null_frac", "float4"),
    ("avg_width", "int4"),
    ("n_distinct", "float4"),
    ("most_common_vals", "text"),
    ("most_common_freqs", "float4[]"),
    ("histogram_bounds", "text"),
    ("correlation", "float4"),
    ("most_common_elems", "text"),
    ("most_common_elem_freqs", "float4[]"),
    ("elem_count_histogram", "float4[]"),
    ("range_length_histogram", "text"),
    ("range_empty_frac", "float4"),
    ("range_bounds_histogram", "text"),
];

fn warn(cx: &dyn Cx, e: ext::Error) {
    cx.notice(e);
}

pub(super) fn import(
    cx: &dyn Cx,
    t: &ForeignTable,
    va_cols: &[String],
    verbose: bool,
) -> Result<Option<f64>> {
    // the table's option overrides the server's
    let on = (t.server.options.iter().chain(&t.options))
        .filter(|(k, _)| k == "import_stats")
        .last()
        .is_some_and(|(k, v)| option::def_bool(k, v).unwrap_or(false));
    if !on {
        return Ok(None);
    }
    let (schema, rel) = (t.schema.as_str(), t.name.as_str());
    let has_ext = cx.query(
        &format!(
            "SELECT 1 FROM pg_catalog.pg_statistic_ext WHERE stxrelid = {}",
            t.relid
        ),
        &[],
        true,
        1,
    )?;
    if has_ext.processed > 0 {
        warn(
            cx,
            report!(
                Warning,
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot import statistics for foreign table \"%s.%s\" --- this foreign table has extended statistics objects",
                schema,
                rel
            ),
        );
        return Ok(None);
    }
    if verbose {
        cx.notice(report!(
            Info,
            sqlstate::SUCCESSFUL_COMPLETION,
            "importing statistics for foreign table \"%s.%s\"",
            schema,
            rel
        ));
    }
    let Some(fetched) = fetch(cx, t, va_cols)? else {
        return Ok(None);
    };
    if !store(cx, t, &fetched)? {
        return Ok(None);
    }
    if verbose {
        cx.notice(report!(
            Info,
            sqlstate::SUCCESSFUL_COMPLETION,
            "finished importing statistics for foreign table \"%s.%s\"",
            schema,
            rel
        ));
    }
    Ok(Some(fetched.reltuples))
}

struct Fetched {
    version: i32,
    relpages: u32,
    reltuples: f64,
    /// (local attnum, local name, the remote pg_stats values)
    atts: Vec<(i16, String, Vec<Option<String>>)>,
}

/// `fetch_remote_statistics`: `None` (after a WARNING) to fall back to
/// sampling.
fn fetch(cx: &dyn Cx, t: &ForeignTable, va_cols: &[String]) -> Result<Option<Fetched>> {
    let (schema, rel) = (t.schema.as_str(), t.name.as_str());
    let rschema = ext::fdw::option(&t.options, "schema_name").unwrap_or(schema);
    let rrel = ext::fdw::option(&t.options, "table_name").unwrap_or(rel);
    let conn = connection::connect_server(cx, t.server.oid, false)?;
    let mut conn = conn.borrow_mut();
    let version = conn.server_version();
    // deparseAnalyzeInfoSql
    let sql = format!(
        "SELECT relpages, reltuples, relkind, relhassubclass FROM pg_catalog.pg_class WHERE oid = {}::pg_catalog.regclass",
        deparse::literal(&deparse::relation(t))
    );
    let res = connection::query_rows(&mut conn, &sql, cx)?;
    if res.rows.len() != 1 || res.fields.len() != 4 {
        return Err(ext::error!(
            sqlstate::INTERNAL_ERROR,
            "unexpected result from deparseAnalyzeInfoSql query"
        ));
    }
    let relkind = res.value(0, 2).and_then(|s| s.bytes().next()).unwrap_or(0);
    if !matches!(relkind, b'r' | b'f' | b'm' | b'p') {
        warn(
            cx,
            report!(
                Warning,
                sqlstate::WARNING,
                "could not import statistics for foreign table \"%s.%s\" --- remote table \"%s.%s\" is of relkind \"%c\" which cannot have statistics",
                schema,
                rel,
                rschema,
                rrel,
                (relkind as char).to_string()
            ),
        );
        return Ok(None);
    }
    if matches!(relkind, b'r' | b'f') && res.value(0, 3) == Some("t") {
        warn(
            cx,
            report!(
                Warning,
                sqlstate::FEATURE_NOT_SUPPORTED,
                "could not import statistics for foreign table \"%s.%s\" --- remote table \"%s.%s\" is (or was once) inherited",
                schema,
                rel,
                rschema,
                rrel
            ),
        );
        return Ok(None);
    }
    let reltuples: f64 = res.value(0, 1).and_then(|v| v.parse().ok()).unwrap_or(-1.0);
    let relpages = if relkind == b'p' {
        0
    } else {
        res.value(0, 0).and_then(|v| v.parse().ok()).unwrap_or(0)
    };
    let mut atts = Vec::new();
    if reltuples > 0.0 {
        // build_remattrmap: the columns to analyze, by remote name
        // ponytail: attstattarget 0 columns aren't skipped (not in the API)
        let mut map: Vec<(String, i16, String)> = (t.columns.iter())
            .filter(|a| !a.dropped && (va_cols.is_empty() || va_cols.contains(&a.name)))
            .map(|a| (deparse::column_name(t, a.attnum), a.attnum, a.name.clone()))
            .collect();
        map.sort_by(|a, b| a.0.cmp(&b.0));
        if !map.is_empty() {
            let list: Vec<String> = map.iter().map(|m| deparse::literal(&m.0)).collect();
            let cols: Vec<&str> = ATT_STATS.iter().map(|a| a.0).collect();
            // fetch_attstats (remote v17 or later)
            let sql = format!(
                "SELECT DISTINCT ON (attname COLLATE \"C\") attname, {} FROM pg_catalog.pg_stats WHERE schemaname = {} AND tablename = {} AND attname = ANY(ARRAY[{}]) ORDER BY attname COLLATE \"C\", inherited DESC",
                cols.join(", "),
                deparse::literal(rschema),
                deparse::literal(rrel),
                list.join(", ")
            );
            let res = connection::query_rows(&mut conn, &sql, cx)?;
            // match_attrmap: both sorted by remote name, a merge join
            if res.rows.is_empty() {
                warn(
                    cx,
                    report!(
                        Warning,
                        sqlstate::WARNING,
                        "could not import statistics for foreign table \"%s.%s\" --- remote table \"%s.%s\" has no attribute statistics to import",
                        schema,
                        rel,
                        rschema,
                        rrel
                    ),
                );
                return Ok(None);
            }
            for (remote, attnum, name) in map {
                let Some(row) = (0..res.rows.len()).find(|&r| res.value(r, 0) == Some(&remote))
                else {
                    warn(
                        cx,
                        report!(
                            Warning,
                            sqlstate::WARNING,
                            "could not import statistics for foreign table \"%s.%s\" --- no attribute statistics found for column \"%s\" of remote table \"%s.%s\"",
                            schema,
                            rel,
                            remote,
                            rschema,
                            rrel
                        ),
                    );
                    return Ok(None);
                };
                let vals = (1..=ATT_STATS.len())
                    .map(|c| res.value(row, c).map(str::to_string))
                    .collect();
                atts.push((attnum, name, vals));
            }
        }
    } else if reltuples == -1.0 {
        warn(
            cx,
            report!(
                Warning,
                sqlstate::WARNING,
                "could not import statistics for foreign table \"%s.%s\" --- remote table \"%s.%s\" has no relation statistics to import",
                schema,
                rel,
                rschema,
                rrel
            ),
        );
        return Ok(None);
    }
    Ok(Some(Fetched {
        version,
        relpages,
        reltuples,
        atts,
    }))
}

/// `import_fetched_statistics`: attribute statistics first (more prone
/// to fail), then the relation's.
fn store(cx: &dyn Cx, t: &ForeignTable, f: &Fetched) -> Result<bool> {
    let (schema, rel) = (t.schema.as_str(), t.name.as_str());
    let target = format!(
        "'schemaname', {}, 'relname', {}, 'version', {}",
        deparse::literal(schema),
        deparse::literal(rel),
        f.version
    );
    let ok = |sql: String| -> Result<bool> {
        let r = cx.query(&sql, &[], false, 0)?;
        Ok(r.rows
            .first()
            .and_then(|r| r[0].as_ref())
            .is_some_and(|d| d.as_bool()))
    };
    for (attnum, name, vals) in &f.atts {
        cx.check_for_interrupts()?;
        cx.query(
            &format!(
                "SELECT pg_catalog.pg_clear_attribute_stats({}, {}, {}, false)",
                deparse::literal(schema),
                deparse::literal(rel),
                deparse::literal(name)
            ),
            &[],
            false,
            0,
        )?;
        let mut sql = format!(
            "SELECT pg_catalog.pg_restore_attribute_stats({target}, 'attnum', {attnum}::pg_catalog.int2, 'inherited', false"
        );
        for ((arg, typ), v) in ATT_STATS.iter().zip(vals) {
            if let Some(v) = v {
                sql.push_str(&format!(
                    ", '{arg}', {}::pg_catalog.{typ}",
                    deparse::literal(v)
                ));
            }
        }
        sql.push(')');
        if !ok(sql)? {
            warn(
                cx,
                report!(
                    Warning,
                    sqlstate::WARNING,
                    "could not import statistics for foreign table \"%s.%s\" --- attribute statistics import failed for column \"%s\" of this foreign table",
                    schema,
                    rel,
                    name.as_str()
                ),
            );
            return Ok(false);
        }
    }
    // relallvisible/relallfrozen aren't imported
    let sql = format!(
        "SELECT pg_catalog.pg_restore_relation_stats({target}, 'relpages', {}::pg_catalog.int4, 'reltuples', {}::pg_catalog.float4)",
        f.relpages, f.reltuples
    );
    if !ok(sql)? {
        warn(
            cx,
            report!(
                Warning,
                sqlstate::WARNING,
                "could not import statistics for foreign table \"%s.%s\" --- relation statistics import failed for this foreign table",
                schema,
                rel
            ),
        );
        return Ok(false);
    }
    Ok(true)
}
