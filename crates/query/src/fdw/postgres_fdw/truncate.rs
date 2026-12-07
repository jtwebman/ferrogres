//! `postgresExecForeignTruncate` and `deparseTruncateSql`: one remote
//! TRUNCATE for the tables of a server.

use super::{connect_server, connection, deparse};
use crate::exec::ExecCx;
use errors::{Result, error, sqlstate};
use storage::Oid;

pub(super) fn truncate(
    cx: &ExecCx,
    relids: &[Oid],
    cascade: bool,
    restart_seqs: bool,
) -> Result<()> {
    let cat = cx.io.cat;
    let ft = |r: Oid| cat.foreign_table(r);
    let serverid = relids
        .first()
        .and_then(|&r| ft(r))
        .map_or(0, |f| f.ftserver);
    // the table's `truncatable` overrides the server's, which defaults on
    let truncatable = |opts: Option<&Vec<String>>, dflt: bool| -> Result<bool> {
        for item in opts.into_iter().flatten() {
            let (k, val) = crate::fdw::untransform(item);
            if k == "truncatable" {
                return crate::dblink::def_get_boolean(&k, &val);
            }
        }
        Ok(dflt)
    };
    let server = cat
        .server_by_oid(serverid)
        .and_then(|s| s.srvoptions.as_ref());
    let server_ok = truncatable(server, true)?;
    let mut sql = String::from("TRUNCATE ");
    for (i, &r) in relids.iter().enumerate() {
        if !truncatable(ft(r).and_then(|f| f.ftoptions.as_ref()), server_ok)? {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "foreign table \"%s\" does not allow truncates",
                cat.rel(r).map_or("", |c| c.relname.as_str())
            ));
        }
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&deparse::relation(cat, r));
    }
    sql.push_str(if restart_seqs {
        " RESTART IDENTITY"
    } else {
        " CONTINUE IDENTITY"
    });
    sql.push_str(if cascade { " CASCADE" } else { " RESTRICT" });
    let conn = connect_server(cx, serverid, false)?;
    connection::do_sql_command(&mut conn.borrow_mut(), &sql, Some(cx.cancel))
}
