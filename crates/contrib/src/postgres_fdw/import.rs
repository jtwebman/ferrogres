//! `IMPORT FOREIGN SCHEMA` (postgres_fdw.c `postgresImportForeignSchema`).

use super::connection;
use super::deparse::{self, literal, quote_ident};
use super::option::def_bool;
use ext::fdw::ImportSchema;
use ext::{Cx, Result, error, sqlstate};
use pgclient::Status;

// matches contrib/postgres_fdw/postgres_fdw.c postgresImportForeignSchema
pub(super) fn import_schema(cx: &dyn Cx, stmt: &ImportSchema) -> Result<Vec<String>> {
    let (mut collate, mut default, mut generated, mut not_null) = (true, false, true, true);
    for (k, v) in stmt.options {
        let v = def_bool(k, v)?;
        match k.as_str() {
            "import_collate" => collate = v,
            "import_default" => default = v,
            "import_generated" => generated = v,
            "import_not_null" => not_null = v,
            n => {
                return Err(error!(
                    sqlstate::FDW_INVALID_OPTION_NAME,
                    "invalid option \"%s\"", n
                ));
            }
        }
    }
    let srvname = stmt.server.name.as_str();
    let conn = connection::connect_server(cx, stmt.server.oid, false)?;
    let mut conn = conn.borrow_mut();
    let mut run = |sql: &str| {
        let res = connection::exec_query(&mut conn, sql, Some(cx))?;
        if res.status != Status::TuplesOk {
            return Err(connection::report(&conn, Some(&res), Some(sql)));
        }
        Ok(res)
    };
    let schema = literal(stmt.remote_schema);
    let sql = format!("SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = {schema}");
    if run(&sql)?.rows.len() != 1 {
        return Err(error!(
            sqlstate::FDW_SCHEMA_NOT_FOUND,
            "schema \"%s\" is not present on foreign server \"%s\"", stmt.remote_schema, srvname
        ));
    }
    let mut q = String::from(
        "SELECT relname,   attname,   format_type(atttypid, atttypmod),   attnotnull,   \
         pg_get_expr(adbin, adrelid),   attgenerated,   ",
    );
    q.push_str(if collate {
        "  collname,   collnsp.nspname "
    } else {
        "  NULL, NULL "
    });
    q.push_str(
        "FROM pg_class c   JOIN pg_namespace n ON     relnamespace = n.oid   \
         LEFT JOIN pg_attribute a ON     attrelid = c.oid AND attnum > 0       AND NOT attisdropped   \
         LEFT JOIN pg_attrdef ad ON     adrelid = c.oid AND adnum = attnum ",
    );
    if collate {
        q.push_str(
            "  LEFT JOIN pg_collation coll ON     coll.oid = attcollation   \
             LEFT JOIN pg_namespace collnsp ON     collnsp.oid = collnamespace ",
        );
    }
    q.push_str("WHERE c.relkind IN ('r','v','f','m','p')   AND n.nspname = ");
    q.push_str(&schema);
    // (LIMIT TO may name partitions)
    if stmt.list.is_none_or(|(limit_to, _)| !limit_to) {
        q.push_str(" AND NOT c.relispartition ");
    }
    if let Some((limit_to, tables)) = stmt.list {
        q.push_str(" AND c.relname ");
        if !limit_to {
            q.push_str("NOT ");
        }
        let names: Vec<String> = tables.iter().map(|r| literal(r)).collect();
        q.push_str(&format!("IN ({})", names.join(", ")));
    }
    q.push_str(" ORDER BY c.relname, a.attnum");
    let res = run(&q)?;
    drop(conn);
    let mut cmds = Vec::new();
    let n = res.rows.len();
    let mut i = 0;
    while i < n {
        let table = res.value(i, 0).unwrap_or("").to_string();
        let mut buf = format!("CREATE FOREIGN TABLE {} (\n", quote_ident(&table));
        let mut first = true;
        while i < n && res.value(i, 0) == Some(table.as_str()) {
            let r = i;
            i += 1;
            let Some(attname) = res.value(r, 1) else {
                continue;
            };
            if !first {
                buf.push_str(",\n");
            }
            first = false;
            buf.push_str(&format!(
                "  {} {}",
                quote_ident(attname),
                res.value(r, 2).unwrap_or("")
            ));
            buf.push_str(" OPTIONS (column_name ");
            deparse::string_literal(&mut buf, attname);
            buf.push(')');
            let attdefault = res.value(r, 4);
            let attgenerated = res.value(r, 5).filter(|g| !g.is_empty());
            if collate && let (Some(c), Some(ns)) = (res.value(r, 6), res.value(r, 7)) {
                buf.push_str(&format!(" COLLATE {}.{}", quote_ident(ns), quote_ident(c)));
            }
            if default && let (Some(d), None) = (attdefault, attgenerated) {
                buf.push_str(&format!(" DEFAULT {d}"));
            }
            if generated && attgenerated == Some("s") {
                buf.push_str(&format!(
                    " GENERATED ALWAYS AS ({}) STORED",
                    attdefault.unwrap_or("")
                ));
            }
            if not_null && res.value(r, 3).is_some_and(|v| v.starts_with('t')) {
                buf.push_str(" NOT NULL");
            }
        }
        buf.push_str(&format!(
            "\n) SERVER {}\nOPTIONS (schema_name ",
            quote_ident(srvname)
        ));
        deparse::string_literal(&mut buf, stmt.remote_schema);
        buf.push_str(", table_name ");
        deparse::string_literal(&mut buf, &table);
        buf.push_str(");");
        cmds.push(buf);
    }
    Ok(cmds)
}
