//! XMLTABLE in FROM (src/backend/parser/parse_clause.c
//! transformRangeTableFunc).

use super::{CoercionContext, ExprKind, JoinNode, NsItem, ParseState};
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, CoercionForm};
use types::typoid::{INT4, TEXT, XML};

const CONSTRUCT: &str = "XMLTABLE";

impl ParseState<'_> {
    fn xmltable_expr(&mut self, n: &ast::Node, target: types::Oid, typmod: i32) -> Result<Expr> {
        let e = self.with_kind(ExprKind::FromFunction, |ps| ps.transform_expr(n))?;
        let t = e.typ();
        let loc = e.location();
        // coerce_to_specific_type_typmod
        let Some(mut e) = self.cx.coerce_to_target_type(
            e,
            t,
            target,
            typmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )?
        else {
            return Err(self.pos(
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "argument of %s must be type %s, not type %s",
                    CONSTRUCT,
                    self.cx.format_type(target),
                    self.cx.format_type(t)
                ),
                loc,
            ));
        };
        super::collate::assign_expr_collations(self.cx.cat, &mut e);
        Ok(e)
    }

    /// matches src/backend/parser/parse_clause.c transformRangeTableFunc
    /// (+ addRangeTableEntryForTableFunc)
    pub(super) fn transform_range_table_func(
        &mut self,
        rtf: &ast::RangeTableFunc,
    ) -> Result<(JoinNode, NsItem, Vec<NsItem>)> {
        let saved = std::mem::replace(&mut self.lateral_active, true);
        let r = self.xmltable_body(rtf);
        self.lateral_active = saved;
        let mut tf = r?;
        tf.lateral = rtf.lateral || tf.is_lateral();

        let alias = rtf.alias.as_ref().map(|a| Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.clone(),
        });
        let aliasname = alias
            .as_ref()
            .map_or("xmltable".to_string(), |a| a.aliasname.clone());
        let aliases = alias.as_ref().map_or(&[][..], |a| &a.colnames[..]);
        if aliases.len() > tf.colnames.len() {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "%s function has %d columns available but %d columns specified",
                CONSTRUCT,
                tf.colnames.len(),
                aliases.len()
            ));
        }
        let eref = Alias {
            aliasname,
            colnames: (tf.colnames.iter().enumerate())
                .map(|(i, c)| aliases.get(i).unwrap_or(c).clone())
                .collect(),
        };
        let rtindex = self.rtable.len() + 1;
        let columns = (0..tf.colnames.len())
            .map(|i| {
                Some(super::var(
                    rtindex,
                    i as i16 + 1,
                    tf.coltypes[i],
                    tf.coltypmods[i],
                    tf.colcollations[i],
                ))
            })
            .collect();
        self.add_rte(RangeTblEntry {
            kind: RteKind::TableFunc(Box::new(tf)),
            alias,
            eref: eref.clone(),
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        });
        let ns = NsItem {
            rtindex,
            names: eref,
            columns,
            rel_visible: true,
            cols_visible: true,
            lateral_only: false,
            lateral_ok: true,
            returning: Default::default(),
            dontexpand: 0,
        };
        Ok((JoinNode::Rel(rtindex), ns.clone(), vec![ns]))
    }

    fn xmltable_body(&mut self, rtf: &ast::RangeTableFunc) -> Result<TableFunc> {
        let rowexpr = self.xmltable_expr(&rtf.rowexpr, TEXT, -1)?;
        let docexpr = self.xmltable_expr(&rtf.docexpr, XML, -1)?;
        let n = rtf.columns.len();
        let mut x = XmlTable {
            ns_uris: Vec::new(),
            ns_names: Vec::new(),
            rowexpr,
            colexprs: Vec::with_capacity(n),
            coldefexprs: Vec::with_capacity(n),
            notnulls: Vec::with_capacity(n),
            ordinalitycol: -1,
        };
        let mut colnames = Vec::with_capacity(n);
        let mut coltypes = Vec::with_capacity(n);
        let mut coltypmods = Vec::with_capacity(n);
        let mut colcollations = Vec::with_capacity(n);
        for (colno, rawc) in rtf.columns.iter().enumerate() {
            colnames.push(rawc.colname.clone());
            let (typid, typmod) = if rawc.for_ordinality {
                if x.ordinalitycol != -1 {
                    return Err(self.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "only one FOR ORDINALITY column is allowed"
                        ),
                        rawc.location,
                    ));
                }
                x.ordinalitycol = colno as i32;
                (INT4, -1)
            } else {
                let tn = rawc.type_name.as_ref().expect("typed column");
                if tn.setof {
                    return Err(self.pos(
                        error!(
                            sqlstate::INVALID_TABLE_DEFINITION,
                            "column \"%s\" cannot be declared SETOF",
                            &rawc.colname
                        ),
                        rawc.location,
                    ));
                }
                self.typename_type_id_and_mod(tn)?
            };
            coltypes.push(typid);
            coltypmods.push(typmod);
            colcollations.push(self.cx.cat.typ(typid).map_or(0, |t| t.typcollation));
            let colexpr = match &rawc.colexpr {
                Some(e) => Some(self.xmltable_expr(e, TEXT, -1)?),
                None => None,
            };
            let coldefexpr = match &rawc.coldefexpr {
                Some(e) => Some(self.xmltable_expr(e, typid, typmod)?),
                None => None,
            };
            x.colexprs.push(colexpr);
            x.coldefexprs.push(coldefexpr);
            x.notnulls.push(rawc.is_not_null);
            if rtf.columns[..colno]
                .iter()
                .any(|c| c.colname == rawc.colname)
            {
                return Err(self.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "column name \"%s\" is not unique",
                        &rawc.colname
                    ),
                    rawc.location,
                ));
            }
        }
        let mut default_seen = false;
        for r in &rtf.namespaces {
            let uri = self.xmltable_expr(r.val.as_ref().expect("namespace URI"), TEXT, -1)?;
            x.ns_uris.push(uri);
            match &r.name {
                Some(name) => {
                    if x.ns_names.iter().flatten().any(|n| n == name) {
                        return Err(self.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "namespace name \"%s\" is not unique",
                                name
                            ),
                            r.location,
                        ));
                    }
                }
                None => {
                    if default_seen {
                        return Err(self.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "only one default namespace is allowed"
                            ),
                            r.location,
                        ));
                    }
                    default_seen = true;
                }
            }
            x.ns_names.push(r.name.clone());
        }
        Ok(TableFunc {
            docexpr,
            colnames,
            coltypes,
            coltypmods,
            colcollations,
            colvalexprs: Vec::new(),
            plan: TableFuncPlan::Xml(Box::new(x)),
            lateral: false,
            location: Loc(rtf.location),
        })
    }
}
