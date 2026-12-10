//! JSON_TABLE and XMLTABLE: nodeTableFuncscan.c plus the JsonTable routines
//! of utils/adt/jsonpath_exec.c (XMLTABLE's are in xpathfuncs.rs). The rows
//! of one table are built eagerly (stock loads them into a tuplestore too).

use super::ExecCx;
use super::expr::{ExprState, Layout, Row, compile};
use crate::nodes::{JsonTablePlan, TableFunc, TableFuncPlan};
use errors::Result;
use storage::Oid;
use types::Datum;
use types::jsonb;
use types::jsonpath::JsonPath;
use types::jsonpath::exec as jpe;

/// A compiled `JsonTablePlan`.
enum Pl {
    Scan {
        path: JsonPath,
        error_on_error: bool,
        child: Option<Box<Pl>>,
        col_min: i32,
        col_max: i32,
    },
    Join(Box<Pl>, Box<Pl>),
}

/// A compiled table function.
pub enum TableFuncState {
    Json(JsonTableState),
    Xml(super::xpathfuncs::XmlTableState),
}

/// A compiled JSON_TABLE.
pub struct JsonTableState {
    doc: ExprState,
    passing: Vec<(String, Oid, ExprState)>,
    cols: Vec<Option<ExprState>>,
    plan: Pl,
}

/// `JsonTablePlanState`.
enum St {
    Scan {
        found: std::vec::IntoIter<Datum>,
        current: Option<Datum>,
        ordinal: i32,
        nested: Option<Box<St>>,
    },
    Join(Box<St>, Box<St>),
}

fn compile_plan(p: &JsonTablePlan) -> Result<Pl> {
    Ok(match p {
        JsonTablePlan::PathScan(s) => Pl::Scan {
            path: types::jsonpath::decode(s.path.value.as_ref().expect("path").as_bytes())?,
            error_on_error: s.error_on_error,
            child: s
                .child
                .as_ref()
                .map(|c| compile_plan(c).map(Box::new))
                .transpose()?,
            col_min: s.col_min,
            col_max: s.col_max,
        },
        JsonTablePlan::SiblingJoin(l, r) => {
            Pl::Join(Box::new(compile_plan(l)?), Box::new(compile_plan(r)?))
        }
    })
}

pub fn compile_table_func(
    cat: &catalog::CatalogSnapshot,
    tf: &TableFunc,
    layout: &Layout,
) -> Result<TableFuncState> {
    let plan = match &tf.plan {
        TableFuncPlan::Json(p) => p,
        TableFuncPlan::Xml(x) => {
            return Ok(TableFuncState::Xml(super::xpathfuncs::compile_xmltable(
                cat, tf, x, layout,
            )?));
        }
    };
    let crate::nodes::Expr::JsonExpr(j) = &tf.docexpr else {
        unreachable!("JSON_TABLE document is a JsonExpr")
    };
    Ok(TableFuncState::Json(JsonTableState {
        doc: compile(cat, &j.formatted_expr, layout)?,
        passing: j
            .passing_names
            .iter()
            .zip(&j.passing_values)
            .map(|(n, v)| Ok((n.clone(), cat.base_type(v.typ()), compile(cat, v, layout)?)))
            .collect::<Result<_>>()?,
        cols: tf
            .colvalexprs
            .iter()
            .map(|c| c.as_ref().map(|c| compile(cat, c, layout)).transpose())
            .collect::<Result<_>>()?,
        plan: compile_plan(plan)?,
    }))
}

/// Evaluation context of one table.
struct Ev<'a, 'b> {
    cx: &'a ExecCx<'b>,
    vars: Vec<jpe::Var>,
}

impl Pl {
    fn init(&self) -> St {
        match self {
            Pl::Scan { child, .. } => St::Scan {
                found: Vec::new().into_iter(),
                current: None,
                ordinal: 0,
                nested: child.as_ref().map(|c| Box::new(c.init())),
            },
            Pl::Join(l, r) => St::Join(Box::new(l.init()), Box::new(r.init())),
        }
    }

    /// `JsonTableResetRowPattern`: evaluate the path over `item`.
    fn reset(&self, st: &mut St, item: &Datum, ev: &Ev) -> Result<()> {
        let (
            Pl::Scan {
                path,
                error_on_error,
                ..
            },
            St::Scan {
                found,
                current,
                ordinal,
                ..
            },
        ) = (self, st)
        else {
            unreachable!()
        };
        let buf = item.as_arc().cloned().unwrap_or_else(|| Vec::new().into());
        let mut items = Vec::new();
        let r = jpe::execute(
            path,
            &jpe::Vars::List(ev.vars.clone()),
            buf,
            *error_on_error,
            Some(&mut items),
            true,
            ev.cx.io.dt,
        )?;
        if r == jpe::R::Error {
            items.clear();
        }
        let mut data = Vec::with_capacity(items.len());
        for i in &items {
            data.push(jsonb::to_datum(&i.to_jv()?)?);
        }
        *found = data.into_iter();
        *current = None;
        *ordinal = 0;
        Ok(())
    }

    /// `JsonTableResetNestedPlan`.
    fn reset_nested(&self, st: &mut St, parent: &Option<Datum>, ev: &Ev) -> Result<()> {
        match (self, st) {
            (Pl::Scan { .. }, st) => {
                if let Some(p) = parent {
                    self.reset(st, p, ev)?;
                }
            }
            (Pl::Join(l, r), St::Join(ls, rs)) => {
                l.reset_nested(ls, parent, ev)?;
                r.reset_nested(rs, parent, ev)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// `JsonTablePlanNextRow`.
    fn next_row(&self, st: &mut St, ev: &Ev) -> Result<bool> {
        match (self, st) {
            (
                Pl::Scan { child, .. },
                St::Scan {
                    found,
                    current,
                    ordinal,
                    nested,
                },
            ) => {
                if current.is_some()
                    && let (Some(c), Some(n)) = (child, nested.as_mut())
                    && c.next_row(n, ev)?
                {
                    return Ok(true);
                }
                let Some(item) = found.next() else {
                    *current = None;
                    return Ok(false);
                };
                *current = Some(item);
                *ordinal += 1;
                if let (Some(c), Some(n)) = (child, nested.as_mut()) {
                    c.reset_nested(n, current, ev)?;
                    c.next_row(n, ev)?;
                }
                Ok(true)
            }
            (Pl::Join(l, r), St::Join(ls, rs)) => Ok(l.next_row(ls, ev)? || r.next_row(rs, ev)?),
            _ => unreachable!(),
        }
    }

    /// The current row item and ordinal of the path each column belongs to.
    fn fill(&self, st: &St, out: &mut [Option<(Datum, i32)>]) {
        match (self, st) {
            (
                Pl::Scan {
                    child,
                    col_min,
                    col_max,
                    ..
                },
                St::Scan {
                    current,
                    ordinal,
                    nested,
                    ..
                },
            ) => {
                if *col_min >= 0 {
                    for c in *col_min..=*col_max {
                        out[c as usize] = current.clone().map(|d| (d, *ordinal));
                    }
                }
                if let (Some(c), Some(n)) = (child, nested) {
                    c.fill(n, out);
                }
            }
            (Pl::Join(l, r), St::Join(ls, rs)) => {
                l.fill(ls, out);
                r.fill(rs, out);
            }
            _ => unreachable!(),
        }
    }
}

impl TableFuncState {
    /// `tfuncFetchRows`: all rows of the table for the input row `input`
    /// (the LATERAL child row; the column values follow it).
    pub fn rows(&self, input: &Row, cx: &ExecCx) -> Result<Vec<Row>> {
        match self {
            TableFuncState::Json(s) => s.rows(input, cx),
            TableFuncState::Xml(s) => s.rows(input, cx),
        }
    }
}

impl JsonTableState {
    fn rows(&self, input: &Row, cx: &ExecCx) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        let mut vars = Vec::new();
        for (name, typ, e) in &self.passing {
            vars.push(super::sqljson::passing_var(
                cx,
                name,
                *typ,
                e.eval(input, cx, None)?,
            )?);
        }
        let ev = Ev { cx, vars };
        let Some(doc) = self.doc.eval(input, cx, None)? else {
            return Ok(out);
        };
        let mut st = self.plan.init();
        self.plan.reset(&mut st, &doc, &ev)?;
        let mut cur = vec![None; self.cols.len()];
        while self.plan.next_row(&mut st, &ev)? {
            cx.check_cancel()?;
            self.plan.fill(&st, &mut cur);
            let mut row = input.clone();
            for (i, c) in self.cols.iter().enumerate() {
                row.push(match (&cur[i], c) {
                    (None, _) => None,
                    (Some((item, _)), Some(e)) => e.eval(input, cx, Some(&Some(item.clone())))?,
                    (Some((_, ord)), None) => Some(Datum::from_i32(*ord)),
                });
            }
            out.push(row);
        }
        Ok(out)
    }
}
