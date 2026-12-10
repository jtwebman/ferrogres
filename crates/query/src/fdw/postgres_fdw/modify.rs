//! postgres_fdw's INSERT/UPDATE/DELETE of a foreign table
//! (postgres_fdw.c `postgresPlanForeignModify` .. `execute_foreign_modify`,
//! deparse.c `deparseInsertSql`/`UpdateSql`/`DeleteSql`): one prepared
//! statement per result relation, run once per row (or `batch_size` rows
//! at a time for a plain INSERT: `rebuildInsertSql`).

use super::{connect, connection, deparse};
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::exec::typeio;
use crate::fdw::{ForeignModifyState, ModifyRel};
use crate::nodes::CmdType;
use crate::trigger::{BEFORE, DELETE, INSERT, ROW, UPDATE};
use catalog::CatalogSnapshot;
use connection::PgConn;
use errors::Result;
use pgclient::Status;
use storage::Oid;
use types::Datum;

/// `rel->trigdesc->trig_<event>_{before,after}_row`.
fn has_row_trigger(cat: &CatalogSnapshot, relid: Oid, before: bool, event: i16) -> bool {
    cat.triggers(relid).iter().any(|t| {
        t.tgtype & ROW != 0
            && (t.tgtype & BEFORE != 0) == before
            && t.tgtype & parser::ast::TRIGGER_TYPE_INSTEAD == 0
            && t.tgtype & event != 0
    })
}

fn csv(v: &[i16]) -> String {
    v.iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn parse_csv(s: &str) -> Vec<i16> {
    s.split(',').filter_map(|a| a.parse().ok()).collect()
}

/// `deparseReturningList`: ` RETURNING ...` for the columns `attrs` (0: the
/// whole row) plus the whole row if an AFTER ROW trigger needs it; the
/// retrieved attnums.
fn returning(cx: &deparse::Ctx, buf: &mut String, attrs: &[i16], trig_after_row: bool) -> Vec<i16> {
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
/// end of the VALUES clause, has RETURNING, retrieved attnums).
pub(super) fn plan(m: &ModifyRel) -> Vec<String> {
    let cat = m.cat;
    let relid = m.relid;
    let cx = deparse::Ctx {
        cat,
        xact: None,
        relid,
        exts: &[],
        qualify: 0,
        rels: &[],
        subqs: &[],
        upper: false,
    };
    let attrs = cat.columns(relid);
    let target: Vec<i16> = match m.operation {
        CmdType::Insert => deparse::live_columns(cat, relid),
        // (only with the old row: else its unchanged columns would be
        // written as NULLs)
        CmdType::Update if m.old_row && has_row_trigger(cat, relid, true, UPDATE) => {
            deparse::live_columns(cat, relid)
        }
        CmdType::Update => m.updated.clone(),
        _ => Vec::new(),
    };
    let generated = |a: i16| attrs.iter().any(|c| c.attnum == a && c.attgenerated != 0);
    let col = |a: i16| deparse::quote_ident(&deparse::column_name(&cx, relid, a));
    let mut buf = String::new();
    let mut values_end = 0;
    let retrieved = match m.operation {
        CmdType::Insert => {
            buf.push_str("INSERT INTO ");
            buf.push_str(&deparse::relation(cat, relid));
            if target.is_empty() {
                buf.push_str(" DEFAULT VALUES");
            } else {
                let cols: Vec<String> = target.iter().map(|&a| col(a)).collect();
                buf.push_str(&format!("({}) VALUES (", cols.join(", ")));
                let mut pindex = 1;
                let vals: Vec<String> = target
                    .iter()
                    .map(|&a| {
                        if generated(a) {
                            "DEFAULT".to_string()
                        } else {
                            pindex += 1;
                            format!("${}", pindex - 1)
                        }
                    })
                    .collect();
                buf.push_str(&vals.join(", "));
                buf.push(')');
            }
            values_end = buf.len();
            if m.do_nothing {
                buf.push_str(" ON CONFLICT DO NOTHING");
            }
            returning(
                &cx,
                &mut buf,
                &m.returning,
                has_row_trigger(cat, relid, false, INSERT),
            )
        }
        CmdType::Update => {
            buf.push_str("UPDATE ");
            buf.push_str(&deparse::relation(cat, relid));
            buf.push_str(" SET ");
            let mut pindex = 2;
            let sets: Vec<String> = target
                .iter()
                .map(|&a| {
                    if generated(a) {
                        format!("{} = DEFAULT", col(a))
                    } else {
                        pindex += 1;
                        format!("{} = ${}", col(a), pindex - 1)
                    }
                })
                .collect();
            buf.push_str(&sets.join(", "));
            buf.push_str(" WHERE ctid = $1");
            returning(
                &cx,
                &mut buf,
                &m.returning,
                has_row_trigger(cat, relid, false, UPDATE),
            )
        }
        _ => {
            buf.push_str("DELETE FROM ");
            buf.push_str(&deparse::relation(cat, relid));
            buf.push_str(" WHERE ctid = $1");
            returning(
                &cx,
                &mut buf,
                &m.returning,
                has_row_trigger(cat, relid, false, DELETE),
            )
        }
    };
    // postgresGetForeignModifyBatchSize
    let batch = if m.operation != CmdType::Insert {
        String::new()
    } else {
        let p_nums = target.iter().filter(|&&a| !generated(a)).count().max(1);
        let one = !m.plain
            || target.is_empty()
            || has_row_trigger(cat, relid, true, INSERT)
            || has_row_trigger(cat, relid, false, INSERT);
        let n = if one {
            1
        } else {
            super::rel_options(cat, relid)
                .batch_size
                .min(65535 / p_nums)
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

/// `PgFdwModifyState`.
pub(super) struct Modify {
    conn: PgConn,
    relid: Oid,
    query: String,
    /// The columns sent as parameters (generated ones are DEFAULT).
    params: Vec<i16>,
    has_returning: bool,
    retrieved: Vec<i16>,
    p_name: Option<String>,
    /// INSERT batching: rows per statement, the end of the first VALUES
    /// tuple in `query`, every INSERT column (generated ones are DEFAULT),
    /// the rows waiting, and how many rows `p_name` was prepared for.
    batch: usize,
    values_end: usize,
    target: Vec<i16>,
    pending: Vec<Vec<Option<String>>>,
    prepared_rows: usize,
}

/// `postgresBeginForeignModify` / `create_foreign_modify`.
pub(super) fn begin(
    cx: &ExecCx,
    relid: Oid,
    op: CmdType,
    private: &[String],
) -> Result<Box<dyn ForeignModifyState>> {
    let conn = connect(cx, relid, true)?;
    let attrs = cx.io.cat.columns(relid);
    let params = parse_csv(&private[1])
        .into_iter()
        .filter(|&a| attrs.iter().any(|c| c.attnum == a && c.attgenerated == 0))
        .collect();
    Ok(Box::new(Shared(std::rc::Rc::new(std::cell::RefCell::new(
        Modify {
            conn,
            relid,
            query: private[0].clone(),
            params,
            has_returning: private[3] == "true",
            retrieved: parse_csv(&private[4]),
            p_name: None,
            batch: if op == CmdType::Insert {
                private.get(5).and_then(|b| b.parse().ok()).unwrap_or(1)
            } else {
                1
            },
            values_end: private[2].parse().unwrap_or(0),
            target: parse_csv(&private[1]),
            pending: Vec::new(),
            prepared_rows: 1,
        },
    )))))
}

impl Modify {
    /// `prepare_foreign_modify`: the statement for `rows` rows (the plan's
    /// own for one; `rebuildInsertSql`'s otherwise).
    fn prepare(&mut self, cx: &ExecCx, rows: usize) -> Result<()> {
        if self.p_name.is_some() && self.prepared_rows == rows {
            return Ok(());
        }
        let env = cx.io.env.expect("connected");
        let attrs = cx.io.cat.columns(self.relid);
        let mut query = self.query.clone();
        if rows > 1 {
            let mut buf = self.query[..self.values_end].to_string();
            let mut pindex = self.params.len() + 1;
            for _ in 1..rows {
                let vals: Vec<String> = self
                    .target
                    .iter()
                    .map(|&a| {
                        if attrs.iter().any(|c| c.attnum == a && c.attgenerated != 0) {
                            "DEFAULT".to_string()
                        } else {
                            pindex += 1;
                            format!("${}", pindex - 1)
                        }
                    })
                    .collect();
                buf.push_str(&format!(", ({})", vals.join(", ")));
            }
            buf.push_str(&self.query[self.values_end..]);
            query = buf;
        }
        let mut conn = self.conn.borrow_mut();
        if let Some(old) = self.p_name.take() {
            let sql = format!("DEALLOCATE {old}");
            let res = connection::exec_query(&mut conn, &sql, Some(cx.cancel))?;
            if res.status != Status::CommandOk {
                return Err(connection::report(&conn, Some(&res), Some(&sql)));
            }
        }
        let name = format!(
            "pgsql_fdw_prep_{}",
            connection::prep_stmt_number(&env.session.pgfdw)
        );
        if !conn.send_prepare(&name, &query, &[]) {
            return Err(connection::report(&conn, None, Some(&query)));
        }
        let res = connection::get_result(&mut conn, Some(cx.cancel))?;
        if res.as_ref().is_none_or(|r| r.status != Status::CommandOk) {
            return Err(connection::report(&conn, res.as_ref(), Some(&query)));
        }
        self.p_name = Some(name);
        self.prepared_rows = rows;
        Ok(())
    }

    /// `execute_foreign_modify` of the waiting rows of a batch (they have
    /// no RETURNING).
    fn flush(&mut self, cx: &ExecCx) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let rows = std::mem::take(&mut self.pending);
        self.prepare(cx, rows.len())?;
        let values: Vec<Option<String>> = rows.into_iter().flatten().collect();
        let name = self.p_name.clone().unwrap();
        let mut conn = self.conn.borrow_mut();
        if !conn.send_query_prepared(&name, &values) {
            return Err(connection::report(&conn, None, Some(&self.query)));
        }
        match connection::get_result(&mut conn, Some(cx.cancel))? {
            Some(r) if r.status == Status::CommandOk => Ok(()),
            r => Err(connection::report(&conn, r.as_ref(), Some(&self.query))),
        }
    }
}

/// The modify state as the executor holds it. A batch with rows waiting
/// is also in the session's list, so a BEFORE ROW trigger can flush it
/// ([`flush_pending`]).
struct Shared(std::rc::Rc<std::cell::RefCell<Modify>>);

impl ForeignModifyState for Shared {
    fn exec(
        &mut self,
        cx: &ExecCx,
        op: CmdType,
        ctid: Option<&Datum>,
        row: &Row,
    ) -> Result<Option<Row>> {
        let r = self.0.borrow_mut().exec_row(cx, op, ctid, row)?;
        let m = self.0.borrow();
        if !m.pending.is_empty()
            && let Some(env) = cx.io.env
        {
            let mut c = env.session.pgfdw.borrow_mut();
            let me = std::rc::Rc::downgrade(&self.0);
            if !c.pending.iter().any(|w| w.ptr_eq(&me)) {
                c.pending.push(me);
            }
        }
        Ok(r)
    }

    fn end(&mut self, cx: &ExecCx) -> Result<()> {
        self.0.borrow_mut().finish(cx)
    }
}

/// `ExecPendingInserts`: send the rows batches are holding, so a BEFORE
/// ROW trigger sees them.
pub(crate) fn flush_pending(cx: &ExecCx) -> Result<()> {
    let Some(env) = cx.io.env else {
        return Ok(());
    };
    let list = std::mem::take(&mut env.session.pgfdw.borrow_mut().pending);
    for w in list {
        if let Some(m) = w.upgrade()
            && let Ok(mut m) = m.try_borrow_mut()
        {
            m.flush(cx)?;
        }
    }
    Ok(())
}

impl Modify {
    /// `execute_foreign_modify`.
    fn exec_row(
        &mut self,
        cx: &ExecCx,
        op: CmdType,
        ctid: Option<&Datum>,
        row: &Row,
    ) -> Result<Option<Row>> {
        let cat = cx.io.cat;
        let attrs = cat.columns(self.relid);
        self.prepare(cx, if op == CmdType::Insert { self.batch } else { 1 })?;
        // convert_prep_stmt_params
        let mut values: Vec<Option<String>> = Vec::new();
        if matches!(op, CmdType::Update | CmdType::Delete) {
            let Some(c) = ctid else {
                return Err(errors::error!(
                    errors::sqlstate::INTERNAL_ERROR,
                    "ctid is NULL"
                ));
            };
            values.push(Some(deparse::output(cat, typeio::oid::TID, c)));
        }
        if op != CmdType::Delete {
            for &a in &self.params {
                values.push(
                    row[a as usize - 1]
                        .as_ref()
                        .map(|d| deparse::output(cat, attrs[a as usize - 1].atttypid, d)),
                );
            }
        }
        if op == CmdType::Insert && self.batch > 1 {
            self.pending.push(values);
            if self.pending.len() >= self.batch {
                self.flush(cx)?;
            }
            return Ok(Some(row.clone()));
        }
        let name = self.p_name.clone().unwrap();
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
            let res = connection::get_result(&mut conn, Some(cx.cancel))?;
            match res {
                Some(r) if r.status == want => r,
                r => return Err(connection::report(&conn, r.as_ref(), Some(&self.query))),
            }
        };
        if self.has_returning {
            if res.rows.is_empty() {
                return Ok(None);
            }
            return Ok(Some(
                super::make_row(cx, self.relid, &self.retrieved, &res, 0)?.0,
            ));
        }
        Ok((res.cmd_tuples() > 0).then(|| row.clone()))
    }

    /// `finish_foreign_modify`.
    fn finish(&mut self, cx: &ExecCx) -> Result<()> {
        self.flush(cx)?;
        let Some(name) = self.p_name.take() else {
            return Ok(());
        };
        let sql = format!("DEALLOCATE {name}");
        let mut conn = self.conn.borrow_mut();
        let res = connection::exec_query(&mut conn, &sql, Some(cx.cancel))?;
        if res.status != Status::CommandOk {
            return Err(connection::report(&conn, Some(&res), Some(&sql)));
        }
        Ok(())
    }
}

/// `postgresPlanDirectModify` of a base relation: `fdw_private` is (SQL,
/// retrieved attnums). The WHERE clause is the scan's own.
pub(super) fn plan_direct(d: &crate::fdw::DirectRel) -> Option<Vec<String>> {
    let cat = d.cat;
    let o = super::rel_options(cat, d.relid);
    let cx = deparse::Ctx {
        cat,
        xact: None,
        relid: d.relid,
        exts: &o.extensions,
        qualify: 0,
        rels: &[],
        subqs: &[],
        upper: false,
    };
    // a `$n` needs the remote parameter list (ponytail: not pushed down)
    let needs_param = |q: &crate::nodes::Expr| {
        let mut found = false;
        crate::nodes::walk_expr(q, 0, &mut |e, depth| {
            found |= matches!(e, crate::nodes::Expr::Param(_))
                || matches!(e, crate::nodes::Expr::Var(v) if v.varlevelsup > depth);
            !found
        });
        found
    };
    if d.set
        .iter()
        .any(|(_, e)| needs_param(e) || !deparse::is_foreign_expr(&cx, e))
    {
        return None;
    }
    let mut buf = String::new();
    if d.operation == CmdType::Update {
        buf.push_str("UPDATE ");
        buf.push_str(&deparse::relation(cat, d.relid));
        buf.push_str(" SET ");
        let mut e2s = deparse::Expr2Sql {
            cx: &cx,
            buf: std::mem::take(&mut buf),
            params: None,
            marks: Vec::new(),
        };
        for (i, (a, e)) in d.set.iter().enumerate() {
            if i > 0 {
                e2s.buf.push_str(", ");
            }
            e2s.buf
                .push_str(&deparse::quote_ident(&deparse::column_name(
                    &cx, d.relid, *a,
                )));
            e2s.buf.push_str(" = ");
            e2s.expr(e);
        }
        buf = e2s.buf;
    } else {
        buf.push_str("DELETE FROM ");
        buf.push_str(&deparse::relation(cat, d.relid));
    }
    buf.push_str(d.scan.get(3).map_or("", String::as_str));
    let retrieved = returning(&cx, &mut buf, &d.returning, false);
    Some(vec![buf, csv(&retrieved)])
}

/// `postgresBeginDirectModify` and `postgresIterateDirectModify`: run the
/// remote UPDATE or DELETE, and read what RETURNING sends back.
pub(super) fn exec_direct(
    cx: &ExecCx,
    relid: Oid,
    private: &[String],
    values: &[Option<String>],
) -> Result<(u64, Vec<Row>)> {
    let conn = connect(cx, relid, false)?;
    let sql = &private[0];
    let retrieved = parse_csv(&private[1]);
    let mut c = conn.borrow_mut();
    if !c.send_query_params(sql, &[], values) {
        return Err(connection::report(&c, None, Some(sql)));
    }
    let want = if retrieved.is_empty() {
        Status::CommandOk
    } else {
        Status::TuplesOk
    };
    let res = match connection::get_result(&mut c, Some(cx.cancel))? {
        Some(r) if r.status == want => r,
        r => return Err(connection::report(&c, r.as_ref(), Some(sql))),
    };
    drop(c);
    if retrieved.is_empty() {
        return Ok((res.cmd_tuples(), Vec::new()));
    }
    let mut rows = Vec::new();
    for r in 0..res.rows.len() {
        rows.push(super::make_row(cx, relid, &retrieved, &res, r)?.0);
    }
    Ok((rows.len() as u64, rows))
}
