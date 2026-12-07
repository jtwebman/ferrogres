//! `IMPORT FOREIGN SCHEMA` (postgres_fdw.c `postgresImportForeignSchema`).

use super::{connect_server, connection, deparse};
use crate::exec::ExecCx;
use errors::{Result, error, sqlstate};
use parser::ast::{ImportForeignSchemaStmt, ImportForeignSchemaType};
use pgclient::Status;
use storage::Oid;

fn literal(s: &str) -> String {
    let mut b = String::new();
    deparse::string_literal(&mut b, s);
    b
}

// matches contrib/postgres_fdw/postgres_fdw.c postgresImportForeignSchema
pub(super) fn import_schema(
    cx: &ExecCx,
    stmt: &ImportForeignSchemaStmt,
    serverid: Oid,
) -> Result<Vec<String>> {
    let (mut collate, mut default, mut generated, mut not_null) = (true, false, true, true);
    for d in &stmt.options {
        let v = || crate::basetype::def_get_boolean(d);
        match d.defname.as_str() {
            "import_collate" => collate = v()?,
            "import_default" => default = v()?,
            "import_generated" => generated = v()?,
            "import_not_null" => not_null = v()?,
            n => {
                return Err(error!(
                    sqlstate::FDW_INVALID_OPTION_NAME,
                    "invalid option \"%s\"", n
                ));
            }
        }
    }
    let cat = cx.io.cat;
    let srvname = cat
        .server_by_oid(serverid)
        .map_or(String::new(), |s| s.srvname.clone());
    let conn = connect_server(cx, serverid, false)?;
    let mut conn = conn.borrow_mut();
    let run = |conn: &mut pgclient::Conn, sql: &str| {
        let res = connection::exec_query(conn, sql, Some(cx.cancel))?;
        if res.status != Status::TuplesOk {
            return Err(connection::report(conn, Some(&res), Some(sql)));
        }
        Ok(res)
    };
    let sql = format!(
        "SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = {}",
        literal(&stmt.remote_schema)
    );
    if run(&mut conn, &sql)?.rows.len() != 1 {
        return Err(error!(
            sqlstate::FDW_SCHEMA_NOT_FOUND,
            "schema \"%s\" is not present on foreign server \"%s\"",
            stmt.remote_schema.as_str(),
            srvname.as_str()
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
    q.push_str(&literal(&stmt.remote_schema));
    if stmt.list_type != ImportForeignSchemaType::LimitTo {
        q.push_str(" AND NOT c.relispartition ");
    }
    if stmt.list_type != ImportForeignSchemaType::All {
        q.push_str(" AND c.relname ");
        if stmt.list_type == ImportForeignSchemaType::Except {
            q.push_str("NOT ");
        }
        q.push_str("IN (");
        let names: Vec<String> = stmt
            .table_list
            .iter()
            .map(|r| literal(&r.relname))
            .collect();
        q.push_str(&names.join(", "));
        q.push(')');
    }
    q.push_str(" ORDER BY c.relname, a.attnum");
    let res = run(&mut conn, &q)?;
    drop(conn);
    let mut cmds = Vec::new();
    let n = res.rows.len();
    let mut i = 0;
    while i < n {
        let table = res.value(i, 0).unwrap_or("").to_string();
        let mut buf = format!("CREATE FOREIGN TABLE {} (\n", deparse::quote_ident(&table));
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
                deparse::quote_ident(attname),
                res.value(r, 2).unwrap_or("")
            ));
            buf.push_str(" OPTIONS (column_name ");
            deparse::string_literal(&mut buf, attname);
            buf.push(')');
            let attdefault = res.value(r, 4);
            let attgenerated = res.value(r, 5).filter(|g| !g.is_empty());
            if collate && let (Some(c), Some(ns)) = (res.value(r, 6), res.value(r, 7)) {
                buf.push_str(&format!(
                    " COLLATE {}.{}",
                    deparse::quote_ident(ns),
                    deparse::quote_ident(c)
                ));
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
            deparse::quote_ident(&srvname)
        ));
        deparse::string_literal(&mut buf, &stmt.remote_schema);
        buf.push_str(", table_name ");
        deparse::string_literal(&mut buf, &table);
        buf.push_str(");");
        cmds.push(buf);
    }
    Ok(cmds)
}
