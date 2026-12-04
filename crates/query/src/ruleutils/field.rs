//! `get_name_for_var_field`: the name of a field of a composite value.

use super::*;

impl<'a, 'b> Dp<'a, 'b> {
    /// `get_expr_result_tupdesc` + attribute name: field `fieldno` of the
    /// composite value `e` (a function's OUT parameters, a ROW()'s or
    /// blessed record constant's columns, or a named composite type's
    /// columns).
    fn result_field_name(&self, e: &Expr, fieldno: usize) -> String {
        let cat = self.cat();
        if let Expr::Row(r) = e
            && r.row_typeid == catalog::pseudo::RECORD
            && let Some(n) = r.colnames.get(fieldno - 1)
        {
            return n.clone();
        }
        if let Expr::Const(k) = e
            && k.consttype == catalog::pseudo::RECORD
            && let Some((_, typmod)) = k.value.as_ref().and_then(catalog::record::type_and_typmod)
            && let Ok(d) = catalog::record::lookup_record(&cat.rows.record_types, typmod)
            && let Some(a) = d.attrs.get(fieldno - 1)
        {
            return a.name.clone();
        }
        if let Expr::Func(f) = e
            && let Some(p) = cat.proc(f.funcid)
            && p.prorettype == catalog::pseudo::RECORD
            && let Some(modes) = &p.proargmodes
        {
            let outs: Vec<usize> = modes
                .iter()
                .enumerate()
                .filter(|(_, m)| matches!(**m, b'o' | b'b' | b't'))
                .map(|(i, _)| i)
                .collect();
            if let Some(&i) = outs.get(fieldno - 1) {
                return match p.proargnames.as_ref().and_then(|n| n.get(i)) {
                    Some(n) if !n.is_empty() => n.clone(),
                    _ => format!("column{fieldno}"),
                };
            }
        }
        if let Some(t) = cat.typ(cat.base_type(e.typ()))
            && t.typrelid != 0
            && let Some(a) = cat.attribute(t.typrelid, fieldno as i16)
        {
            return a.attname.clone();
        }
        "???".into()
    }

    /// `get_name_for_var_field`.
    pub(super) fn field_name(&mut self, e: &Expr, fieldno: usize, levelsup: usize) -> String {
        let Expr::Var(v) = e else {
            return self.result_field_name(e, fieldno);
        };
        if v.vartype != catalog::pseudo::RECORD {
            return self.result_field_name(e, fieldno);
        }
        let n = self.ns.len();
        let lev = v.varlevelsup as usize + levelsup;
        if lev >= n || v.varattno <= 0 {
            return "???".into();
        }
        let sub = self.ns[n - 1 - lev]
            .subq
            .get(v.varno.wrapping_sub(1))
            .cloned()
            .flatten();
        // the query read and the level it sits under
        let (sq, lev) = match sub {
            Some(super::Sub::Query(q)) => (*q, lev),
            Some(super::Sub::Cte(name, up)) => {
                let owner = lev + up as usize;
                let q = (owner < n).then(|| &self.ns[n - 1 - owner]).and_then(|ns| {
                    let i = ns.ctes.iter().position(|c| *c == name)?;
                    ns.cte_queries.get(i).cloned()
                });
                match q {
                    Some(q) => (q, owner),
                    None => return "???".into(),
                }
            }
            None => return "???".into(),
        };
        let Some(tle) = sq.target_list.iter().find(|t| t.resno == v.varattno) else {
            return "???".into();
        };
        if matches!(tle.expr, Expr::Var(_)) {
            // The subquery's own namespace on top of the outer levels.
            let tail = self.ns.split_off(n - lev);
            let ns = self.query_ns(&sq);
            self.ns.push(ns);
            let r = self.field_name(&tle.expr, fieldno, 0);
            self.ns.pop();
            self.ns.extend(tail);
            r
        } else {
            self.result_field_name(&tle.expr, fieldno)
        }
    }
}
