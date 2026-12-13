//! postgres_fdw's INSERT/UPDATE/DELETE of a foreign table
//! (postgres_fdw.c `postgresPlanForeignModify` .. `execute_foreign_modify`,
//! deparse.c `deparseInsertSql`/`UpdateSql`/`DeleteSql`): one prepared
//! statement per result relation, run once per row (or `batch_size` rows
//! at a time for a plain INSERT: `rebuildInsertSql`); the direct
//! UPDATE/DELETE (`postgresPlanDirectModify`); TRUNCATE
//! (`postgresExecForeignTruncate`, `deparseTruncateSql`).

use super::connection::{self, PgConn};
use super::deparse::{self, Ctx};
use super::{TID, csv, make_row, parse_csv, process_query_params, rel_options};
use ext::fdw::{self, Expr, ForeignTable, Operation};
use ext::{Cx, Datum, Oid, Result, error, sqlstate};
use pgclient::Status;

// pg_trigger.tgtype bits (trigger.h TRIGGER_TYPE_*)
const ROW: i16 = 1 << 0;
const BEFORE: i16 = 1 << 1;
const INSERT: i16 = 1 << 2;
const DELETE: i16 = 1 << 3;
const UPDATE: i16 = 1 << 4;
const INSTEAD: i16 = 1 << 6;

/// `rel->trigdesc->trig_<event>_{before,after}_row`.
fn has_row_trigger(t: &ForeignTable, before: bool, event: i16) -> bool {
    t.triggers
        .iter()
        .any(|&g| g & ROW != 0 && (g & BEFORE != 0) == before && g & INSTEAD == 0 && g & event != 0)
}

fn is_generated(t: &ForeignTable, a: i16) -> bool {
    t.columns.iter().any(|c| c.attnum == a && c.generated)
}

/// `deparseReturningList`: ` RETURNING ...` for the columns `attrs` (0: the
/// whole row) plus the whole row if an AFTER ROW trigger needs it; the
/// retrieved attnums.
fn returning(cx: &Ctx, buf: &mut String, attrs: &[i16], trig_after_row: bool) -> Vec<i16> {
    let mut used = attrs.to_vec();
    if trig_after_row {
        used.push(0);
    }
    if used.is_empty() {
        return Vec::new();
    }
    deparse::target_list(cx, buf, &used, true)
}

/// `postgresPlanForeignModify`: `fdw_private` is (SQL, target attnums,
/// end of the VALUES clause, has RETURNING, retrieved attnums, batch size).
pub(super) fn plan(cx: &dyn Cx, m: &fdw::ModifyRel) -> Vec<String> {
    let t = m.table;
    let dcx = Ctx::new(cx, t, &[]);
    let target: Vec<i16> = match m.operation {
        Operation::Insert => deparse::live_columns(t),
        Operation::Update if has_row_trigger(t, true, UPDATE) => deparse::live_columns(t),
        Operation::Update => m.updated.to_vec(),
        Operation::Delete => Vec::new(),
    };
    let col = |a: i16| deparse::quote_ident(&deparse::column_name(t, a));
    let mut buf = String::new();
    let mut values_end = 0;
    let event = match m.operation {
        Operation::Insert => INSERT,
        Operation::Update => UPDATE,
        Operation::Delete => DELETE,
    };
    match m.operation {
        Operation::Insert => {
            buf.push_str("INSERT INTO ");
            buf.push_str(&deparse::relation(t));
            if target.is_empty() {
                buf.push_str(" DEFAULT VALUES");
            } else {
                let cols: Vec<String> = target.iter().map(|&a| col(a)).collect();
                buf.push_str(&format!("({}) VALUES (", cols.join(", ")));
                buf.push_str(&values(t, &target, 1).join(", "));
                buf.push(')');
            }
            values_end = buf.len();
            if m.do_nothing {
                buf.push_str(" ON CONFLICT DO NOTHING");
            }
        }
        Operation::Update => {
            buf.push_str("UPDATE ");
            buf.push_str(&deparse::relation(t));
            buf.push_str(" SET ");
            let sets: Vec<String> = (target.iter().zip(values(t, &target, 2)))
                .map(|(&a, v)| format!("{} = {v}", col(a)))
                .collect();
            buf.push_str(&sets.join(", "));
            buf.push_str(" WHERE ctid = $1");
        }
        Operation::Delete => {
            buf.push_str("DELETE FROM ");
            buf.push_str(&deparse::relation(t));
            buf.push_str(" WHERE ctid = $1");
        }
    }
    let retrieved = returning(
        &dcx,
        &mut buf,
        m.returning,
        has_row_trigger(t, false, event),
    );
    // postgresGetForeignModifyBatchSize
    let batch = if m.operation != Operation::Insert {
        String::new()
    } else {
        let p_nums = target
            .iter()
            .filter(|&&a| !is_generated(t, a))
            .count()
            .max(1);
        let one = !m.plain
            || target.is_empty()
            || has_row_trigger(t, true, INSERT)
            || has_row_trigger(t, false, INSERT);
        let n = if one {
            1
        } else {
            rel_options(cx, t).batch_size.min(65535 / p_nums)
        };
        n.to_string()
    };
    vec![
        buf,
        csv(&target),
        values_end.to_string(),
        (!retrieved.is_empty()).to_string(),
        csv(&retrieved),
        batch,
    ]
}

/// The VALUES (or SET) items of columns `target`, parameters numbered
/// from `first` (generated columns are DEFAULT).
fn values(t: &ForeignTable, target: &[i16], first: usize) -> Vec<String> {
    let mut n = first;
    (target.iter())
        .map(|&a| {
            if is_generated(t, a) {
                "DEFAULT".to_string()
            } else {
                n += 1;
                format!("${}", n - 1)
            }
        })
        .collect()
}

/// `PgFdwModifyState`.
struct Modify {
    conn: PgConn,
    table: ForeignTable,
    query: String,
    /// The columns sent as parameters (generated ones are DEFAULT).
    params: Vec<i16>,
    has_returning: bool,
    retrieved: Vec<i16>,
    p_name: Option<String>,
    /// INSERT batching: rows per statement, the end of the first VALUES
    /// tuple in `query`, every INSERT column, and how many rows `p_name`
    /// was prepared for.
    batch: usize,
    values_end: usize,
    target: Vec<i16>,
    prepared_rows: usize,
    /// The statement `p_name` is (`fmstate->query` after a rebuild).
    p_query: String,
    /// The ctid the last row came back with (`tts_tid`).
    ctid: Option<Datum>,
}

/// `postgresBeginForeignModify` / `create_foreign_modify`.
pub(super) fn begin(
    cx: &dyn Cx,
    t: &ForeignTable,
    op: Operation,
    private: &[String],
) -> Result<Box<dyn fdw::ForeignModify>> {
    let conn = connection::connect_server(cx, t.server.oid, true)?;
    let at = |i: usize| private.get(i).map_or("", String::as_str);
    let target = parse_csv(at(1));
    Ok(Box::new(Modify {
        conn,
        table: t.clone(),
        query: at(0).to_string(),
        params: (target.iter().copied())
            .filter(|&a| !is_generated(t, a))
            .collect(),
        has_returning: at(3) == "true",
        retrieved: parse_csv(at(4)),
        p_name: None,
        batch: match op {
            Operation::Insert => at(5).parse().unwrap_or(1),
            _ => 1,
        },
        values_end: at(2).parse().unwrap_or(0),
        target,
        prepared_rows: 1,
        p_query: at(0).to_string(),
        ctid: None,
    }))
}

impl Modify {
    /// `prepare_foreign_modify`: the statement for `rows` rows (the plan's
    /// own for one; `rebuildInsertSql`'s otherwise).
    fn prepare(&mut self, cx: &dyn Cx, rows: usize) -> Result<()> {
        if self.p_name.is_some() && self.prepared_rows == rows {
            return Ok(());
        }
        let mut query = self.query.clone();
        if rows > 1 {
            let mut buf = self.query[..self.values_end].to_string();
            for k in 1..rows {
                let first = k * self.params.len() + 1;
                let vals = values(&self.table, &self.target, first);
                buf.push_str(&format!(", ({})", vals.join(", ")));
            }
            buf.push_str(&self.query[self.values_end..]);
            query = buf;
        }
        let name = format!("pgsql_fdw_prep_{}", connection::prep_stmt_number(cx)?);
        let mut conn = self.conn.borrow_mut();
        if let Some(old) = self.p_name.take() {
            let sql = format!("DEALLOCATE {old}");
            let res = connection::exec_query(&mut conn, &sql, Some(cx))?;
            if res.status != Status::CommandOk {
                return Err(connection::report(&conn, Some(&res), Some(&sql)));
            }
        }
        if !conn.send_prepare(&name, &query, &[]) {
            return Err(connection::report(&conn, None, Some(&query)));
        }
        let res = connection::get_result(&mut conn, Some(cx))?;
        if res.as_ref().is_none_or(|r| r.status != Status::CommandOk) {
            return Err(connection::report(&conn, res.as_ref(), Some(&query)));
        }
        self.p_name = Some(name);
        self.prepared_rows = rows;
        self.p_query = query;
        Ok(())
    }

    /// `convert_prep_stmt_params`.
    fn values(
        &self,
        cx: &dyn Cx,
        ctid: Option<&Option<Datum>>,
        row: Option<&[Option<Datum>]>,
    ) -> Result<Vec<Option<String>>> {
        let mut out = Vec::new();
        if let Some(c) = ctid {
            let Some(c) = c else {
                return Err(error!(sqlstate::INTERNAL_ERROR, "ctid is NULL"));
            };
            out.push(Some(deparse::output(cx, TID, c)));
        }
        if let Some(row) = row {
            for &a in &self.params {
                let typ = self.table.columns[a as usize - 1].typid;
                let v = row.get(a as usize - 1).cloned().flatten();
                out.push(v.map(|d| deparse::output(cx, typ, &d)));
            }
        }
        Ok(out)
    }

    /// `execute_foreign_modify` of one row.
    fn exec_row(
        &mut self,
        cx: &dyn Cx,
        ctid: Option<&Option<Datum>>,
        row: Option<&[Option<Datum>]>,
    ) -> Result<Option<Vec<Option<Datum>>>> {
        self.prepare(cx, 1)?;
        let values = self.values(cx, ctid, row)?;
        let name = self.p_name.clone().expect("prepared");
        let res = {
            let mut conn = self.conn.borrow_mut();
            if !conn.send_query_prepared(&name, &values) {
                return Err(connection::report(&conn, None, Some(&self.query)));
            }
            let want = if self.has_returning {
                Status::TuplesOk
            } else {
                Status::CommandOk
            };
            match connection::get_result(&mut conn, Some(cx))? {
                Some(r) if r.status == want => r,
                r => return Err(connection::report(&conn, r.as_ref(), Some(&self.query))),
            }
        };
        if self.has_returning {
            if res.rows.is_empty() {
                return Ok(None);
            }
            let (row, ctid) = make_row(cx, &self.table, &self.retrieved, &res, 0, &[])?;
            self.ctid = ctid;
            return Ok(Some(row));
        }
        Ok((res.cmd_tuples() > 0).then(|| row.map(<[_]>::to_vec).unwrap_or_default()))
    }
}

impl fdw::ForeignModify for Modify {
    fn batch_size(&self) -> usize {
        self.batch
    }

    fn ctid(&self) -> Option<Datum> {
        self.ctid.clone()
    }

    fn insert(&mut self, cx: &dyn Cx, row: &[Option<Datum>]) -> Result<Option<Vec<Option<Datum>>>> {
        self.exec_row(cx, None, Some(row))
    }

    /// `postgresExecForeignBatchInsert` (no RETURNING).
    fn insert_batch(&mut self, cx: &dyn Cx, rows: &[Vec<Option<Datum>>]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.prepare(cx, rows.len())?;
        let mut values = Vec::new();
        for r in rows {
            values.extend(self.values(cx, None, Some(r))?);
        }
        let name = self.p_name.clone().expect("prepared");
        let mut conn = self.conn.borrow_mut();
        if !conn.send_query_prepared(&name, &values) {
            return Err(connection::report(&conn, None, Some(&self.p_query)));
        }
        match connection::get_result(&mut conn, Some(cx))? {
            Some(r) if r.status == Status::CommandOk => Ok(()),
            r => Err(connection::report(&conn, r.as_ref(), Some(&self.p_query))),
        }
    }

    fn update(
        &mut self,
        cx: &dyn Cx,
        junk: &[Option<Datum>],
        row: &[Option<Datum>],
    ) -> Result<Option<Vec<Option<Datum>>>> {
        self.exec_row(cx, Some(junk.first().unwrap_or(&None)), Some(row))
    }

    fn delete(
        &mut self,
        cx: &dyn Cx,
        junk: &[Option<Datum>],
    ) -> Result<Option<Vec<Option<Datum>>>> {
        self.exec_row(cx, Some(junk.first().unwrap_or(&None)), None)
    }

    /// `finish_foreign_modify`.
    fn end(&mut self, cx: &dyn Cx) -> Result<()> {
        let Some(name) = self.p_name.take() else {
            return Ok(());
        };
        let sql = format!("DEALLOCATE {name}");
        let mut conn = self.conn.borrow_mut();
        let res = connection::exec_query(&mut conn, &sql, Some(cx))?;
        if res.status != Status::CommandOk {
            return Err(connection::report(&conn, Some(&res), Some(&sql)));
        }
        Ok(())
    }
}

/// A `$n` needs the remote parameter list (ponytail: not pushed down).
fn needs_param(e: &Expr) -> bool {
    matches!(e, Expr::Param { .. } | Expr::InitPlan { .. })
        || matches!(e, Expr::Var(v) if v.levelsup > 0)
        || e.children().into_iter().any(needs_param)
}

/// `postgresPlanDirectModify` of a base relation: `fdw_private` is (SQL,
/// retrieved attnums). The WHERE clause is the scan's own.
pub(super) fn plan_direct(cx: &dyn Cx, d: &fdw::DirectRel) -> Option<Vec<String>> {
    if let Some(j) = &d.join {
        return plan_direct_join(cx, d, j);
    }
    let t = d.table;
    let o = rel_options(cx, t);
    let dcx = Ctx::new(cx, t, &o.extensions);
    if (d.set.iter()).any(|(_, e)| needs_param(e) || !deparse::is_foreign_expr(&dcx, e)) {
        return None;
    }
    let mut buf = String::new();
    if d.operation == Operation::Update {
        buf.push_str("UPDATE ");
        buf.push_str(&deparse::relation(t));
        buf.push_str(" SET ");
        let mut e2s = deparse::Expr2Sql::new(&dcx, buf, None);
        for (i, (a, e)) in d.set.iter().enumerate() {
            if i > 0 {
                e2s.buf.push_str(", ");
            }
            e2s.buf
                .push_str(&deparse::quote_ident(&deparse::column_name(t, *a)));
            e2s.buf.push_str(" = ");
            e2s.expr(e);
        }
        buf = e2s.buf;
    } else {
        buf.push_str("DELETE FROM ");
        buf.push_str(&deparse::relation(t));
    }
    buf.push_str(d.scan_private.get(3).map_or("", String::as_str));
    let retrieved = returning(&dcx, &mut buf, d.returning, false);
    Some(vec![buf, csv(&retrieved)])
}

/// `postgresPlanDirectModify` of a join (`scanrelid == 0`,
/// `deparseDirectUpdateSql`/`deparseDirectDeleteSql` with the join's FROM
/// list): `fdw_private` is (SQL, retrieved attnums, the other relations'
/// RETURNING columns' types). The join's FROM list and WHERE clause were
/// deparsed with its plan (`join::plan`).
fn plan_direct_join(cx: &dyn Cx, d: &fdw::DirectRel, j: &fdw::DirectJoin) -> Option<Vec<String>> {
    let p = d.scan_private;
    if p.get(9)?.parse::<usize>().ok()? != d.rti {
        return None;
    }
    let (from, wh) = (p.get(10)?, p.get(11)?);
    let t = d.table;
    let o = rel_options(cx, t);
    let rels: Vec<(usize, ForeignTable)> = (j.relations.iter())
        .map(|(r, t)| (*r, (*t).clone()))
        .collect();
    let subqs = super::join::decode_subqs(p.get(8).map_or("", String::as_str));
    let dcx = Ctx {
        rels: &rels,
        subqs: &subqs,
        ..Ctx::new(cx, t, &o.extensions)
    };
    // (the other relations' Vars RETURNING reads are the join's own)
    if (d.set.iter()).any(|(_, e)| needs_param(e) || !deparse::is_foreign_expr(&dcx, e)) {
        return None;
    }
    let mut buf = String::new();
    let alias = format!(" r{}", d.rti);
    if d.operation == Operation::Update {
        buf.push_str("UPDATE ");
        buf.push_str(&deparse::relation(t));
        buf.push_str(&alias);
        buf.push_str(" SET ");
        let mut e2s = deparse::Expr2Sql::new(&dcx, buf, None);
        for (i, (a, e)) in d.set.iter().enumerate() {
            if i > 0 {
                e2s.buf.push_str(", ");
            }
            e2s.buf
                .push_str(&deparse::quote_ident(&deparse::column_name(t, *a)));
            e2s.buf.push_str(" = ");
            e2s.expr(e);
        }
        buf = e2s.buf;
        buf.push_str(" FROM ");
    } else {
        buf.push_str("DELETE FROM ");
        buf.push_str(&deparse::relation(t));
        buf.push_str(&alias);
        buf.push_str(" USING ");
    }
    buf.push_str(from);
    buf.push_str(wh);
    // deparseExplicitTargetList of build_remote_returning's list: the
    // target's columns, then the other relations' (ponytail: the target's
    // first, where stock keeps RETURNING's order)
    let tcx = Ctx {
        qualify: d.rti,
        ..Ctx::new(cx, t, &o.extensions)
    };
    let retrieved = returning(&tcx, &mut buf, d.returning, false);
    if !j.others.is_empty() {
        buf.push_str(if retrieved.is_empty() {
            " RETURNING "
        } else {
            ", "
        });
        let mut e2s = deparse::Expr2Sql::new(&dcx, buf, None);
        for (k, e) in j.others.iter().enumerate() {
            if k > 0 {
                e2s.buf.push_str(", ");
            }
            e2s.expr(e);
        }
        buf = e2s.buf;
    }
    let types: Vec<String> = (j.others.iter())
        .map(|e| format!("{}:{}", e.typ(), e.typmod()))
        .collect();
    Some(vec![buf, csv(&retrieved), types.join(",")])
}

/// `postgresBeginDirectModify` and `postgresIterateDirectModify`: run the
/// remote UPDATE or DELETE, and read what RETURNING sends back.
pub(super) fn exec_direct(
    cx: &dyn Cx,
    scan: &fdw::ScanDesc,
) -> Result<(u64, Vec<Vec<Option<Datum>>>)> {
    let t = scan.table;
    let conn = connection::connect_server(cx, t.server.oid, false)?;
    let sql = scan.private.first().map_or("", String::as_str);
    let retrieved = parse_csv(scan.private.get(1).map_or("", String::as_str));
    let values = process_query_params(cx, scan.params);
    let res = {
        let mut c = conn.borrow_mut();
        if !c.send_query_params(sql, &[], &values) {
            return Err(connection::report(&c, None, Some(sql)));
        }
        let want = match retrieved.is_empty() {
            true => Status::CommandOk,
            false => Status::TuplesOk,
        };
        match connection::get_result(&mut c, Some(cx))? {
            Some(r) if r.status == want => r,
            r => return Err(connection::report(&c, r.as_ref(), Some(sql))),
        }
    };
    // (a join's: the other relations' RETURNING columns follow)
    let others: Vec<(Oid, i32)> = (scan.private.get(2).map_or("", String::as_str).split(','))
        .filter_map(|s| {
            let (t, m) = s.split_once(':')?;
            Some((t.parse().ok()?, m.parse().ok()?))
        })
        .collect();
    if retrieved.is_empty() && others.is_empty() {
        return Ok((res.cmd_tuples(), Vec::new()));
    }
    let rows = (0..res.rows.len())
        .map(|r| {
            let mut row = make_row(cx, t, &retrieved, &res, r, &[])?.0;
            for (k, &(typ, typmod)) in others.iter().enumerate() {
                row.push(match res.value(r, retrieved.len() + k) {
                    Some(s) => Some(cx.type_input(typ, s, typmod)?),
                    None => None,
                });
            }
            Ok(row)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((rows.len() as u64, rows))
}

/// `postgresExecForeignTruncate`: one remote TRUNCATE for the tables of a
/// server.
pub(super) fn truncate(
    cx: &dyn Cx,
    tables: &[&ForeignTable],
    cascade: bool,
    restart_seqs: bool,
) -> Result<()> {
    let Some(first) = tables.first() else {
        return Ok(());
    };
    // the table's `truncatable` overrides the server's, which defaults on
    let truncatable = |opts: &fdw::Options, dflt: bool| -> Result<bool> {
        match fdw::option(opts, "truncatable") {
            Some(v) => super::option::def_bool("truncatable", v),
            None => Ok(dflt),
        }
    };
    let server_ok = truncatable(&first.server.options, true)?;
    let mut sql = String::from("TRUNCATE ");
    for (i, t) in tables.iter().enumerate() {
        if !truncatable(&t.options, server_ok)? {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "foreign table \"%s\" does not allow truncates",
                t.name.as_str()
            ));
        }
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&deparse::relation(t));
    }
    sql.push_str(if restart_seqs {
        " RESTART IDENTITY"
    } else {
        " CONTINUE IDENTITY"
    });
    sql.push_str(if cascade { " CASCADE" } else { " RESTRICT" });
    let conn = connection::connect_server(cx, first.server.oid, false)?;
    connection::do_sql_command(&mut conn.borrow_mut(), &sql, Some(cx))
}
