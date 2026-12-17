//! `transformJsonTable` and friends (src/backend/parser/parse_jsontable.c).

use super::{ExprKind, NsItem, ParseState};
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::{self, JsonBehaviorType as B, JsonTableColumnType as Jc};
use types::Datum;
use types::typoid::{INT4, JSON, JSONB, JSONPATH};

/// `JsonTableParseContext`.
struct Jtx<'a> {
    jt: &'a ast::JsonTable,
    tf: TableFunc,
    path_names: Vec<String>,
    path_id: i32,
    ctx_typ: types::Oid,
}

impl Jtx<'_> {
    fn gen_name(&mut self) -> String {
        let n = format!("json_table_path_{}", self.path_id);
        self.path_id += 1;
        self.path_names.push(n.clone());
        n
    }
}

fn str_const(s: &str, loc: i32) -> ast::Node {
    ast::Node::AConst(ast::AConst {
        val: Some(ast::Value::String(s.to_string())),
        location: loc,
    })
}

impl ParseState<'_> {
    /// `transformJsonTable` + `addRangeTableEntryForTableFunc`.
    pub(super) fn transform_json_table(
        &mut self,
        jt: &ast::JsonTable,
    ) -> Result<(JoinNode, NsItem, Vec<NsItem>)> {
        if let Some(b) = &jt.on_error
            && !matches!(b.btype, B::Error | B::Empty | B::EmptyArray)
        {
            return Err(self.pos(
                error!(sqlstate::SYNTAX_ERROR, "invalid %s behavior", "ON ERROR").detail(
                    "Only EMPTY [ ARRAY ] or ERROR is allowed in the top-level ON ERROR clause.",
                    vec![],
                ),
                b.location,
            ));
        }
        let mut root = jt.pathspec.clone();
        let mut jtx = Jtx {
            jt,
            tf: TableFunc {
                docexpr: Expr::Const(null_const()),
                colnames: Vec::new(),
                coltypes: Vec::new(),
                coltypmods: Vec::new(),
                colcollations: Vec::new(),
                colvalexprs: Vec::new(),
                plan: TableFuncPlan::Json(JsonTablePlan::PathScan(JsonTablePathScan {
                    path: null_const(),
                    name: String::new(),
                    error_on_error: false,
                    child: None,
                    col_min: -1,
                    col_max: -1,
                })),
                lateral: false,
                location: Loc(jt.location),
            },
            path_names: Vec::new(),
            path_id: 0,
            ctx_typ: JSONB,
        };
        if root.name.is_none() {
            root.name = Some(jtx.gen_name());
        } else {
            jtx.path_names.push(root.name.clone().unwrap());
        }
        self.check_duplicate_names(&mut jtx, &jt.columns)?;

        let saved = std::mem::replace(&mut self.lateral_active, true);
        let r = self.json_table_body(&mut jtx, &root);
        self.lateral_active = saved;
        r?;

        let mut tf = jtx.tf;
        tf.lateral = jt.lateral || tf.is_lateral();
        let alias = jt.alias.as_ref().map(|a| Alias {
            aliasname: a.aliasname.clone(),
            colnames: a.colnames.clone().into(),
        });
        let aliasname = alias
            .as_ref()
            .map_or("json_table".to_string(), |a| a.aliasname.clone());
        let aliases = alias.as_ref().map_or(&[][..], |a| &a.colnames[..]);
        if aliases.len() > tf.colnames.len() {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "%s function has %d columns available but %d columns specified",
                "JSON_TABLE",
                tf.colnames.len(),
                aliases.len()
            ));
        }
        let colnames: Vec<String> = tf
            .colnames
            .iter()
            .enumerate()
            .map(|(i, c)| aliases.get(i).unwrap_or(c).clone())
            .collect();
        let eref = Alias {
            aliasname,
            colnames: colnames.into(),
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
            .collect::<Vec<_>>()
            .into();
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
            names: eref.into(),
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

    fn json_table_body(&mut self, jtx: &mut Jtx, root: &ast::JsonTablePathSpec) -> Result<()> {
        let jt = jtx.jt;
        let jfe = ast::JsonFuncExpr {
            op: ast::JsonExprOp::Table,
            column_name: None,
            context_item: jt.context_item.clone(),
            pathspec: root.string.clone(),
            passing: jt.passing.clone(),
            output: None,
            on_empty: None,
            on_error: jt.on_error.clone(),
            wrapper: ast::JsonWrapper::Unspec,
            quotes: ast::JsonQuotes::Unspec,
            location: jt.location,
        };
        let mut doc = self.with_kind(ExprKind::FromFunction, |ps| {
            ps.transform_json_func_expr(&jfe)
        })?;
        super::collate::assign_expr_collations(self.cx.cat, &mut doc);
        jtx.ctx_typ = match &doc {
            Expr::JsonExpr(j) => j.formatted_expr.typ(),
            _ => JSONB,
        };
        jtx.tf.docexpr = doc;
        let plan = self.transform_json_table_columns(jtx, &jt.columns, root)?;
        jtx.tf.plan = TableFuncPlan::Json(plan);
        Ok(())
    }

    /// `CheckDuplicateColumnOrPathNames`.
    fn check_duplicate_names(&self, jtx: &mut Jtx, columns: &[ast::JsonTableColumn]) -> Result<()> {
        for c in columns {
            if c.coltype == Jc::Nested {
                let ps = c.pathspec.as_ref().unwrap();
                if let Some(n) = &ps.name {
                    if jtx.path_names.contains(n) {
                        return Err(self.pos(
                            error!(
                                sqlstate::DUPLICATE_ALIAS,
                                "duplicate JSON_TABLE column or path name: %s", n
                            ),
                            ps.name_location,
                        ));
                    }
                    jtx.path_names.push(n.clone());
                }
                self.check_duplicate_names(jtx, &c.columns)?;
            } else {
                let n = c.name.as_ref().unwrap();
                if jtx.path_names.contains(n) {
                    return Err(self.pos(
                        error!(
                            sqlstate::DUPLICATE_ALIAS,
                            "duplicate JSON_TABLE column or path name: %s", n
                        ),
                        c.location,
                    ));
                }
                jtx.path_names.push(n.clone());
            }
        }
        Ok(())
    }

    fn is_composite_type(&self, t: types::Oid) -> bool {
        let cat = self.cx.cat;
        let b = cat.base_type(t);
        b == JSON
            || b == JSONB
            || b == catalog::pseudo::RECORD
            || cat.element_type(b) != 0
            || cat.typ(b).is_some_and(|t| t.typtype == b'c')
    }

    /// `transformJsonTableColumns`.
    fn transform_json_table_columns(
        &mut self,
        jtx: &mut Jtx,
        columns: &[ast::JsonTableColumn],
        pathspec: &ast::JsonTablePathSpec,
    ) -> Result<JsonTablePlan> {
        let error_on_error = jtx
            .jt
            .on_error
            .as_ref()
            .is_some_and(|b| b.btype == B::Error);
        let col_min = jtx.tf.colvalexprs.len();
        let mut ordinality_found = false;
        for rawc in columns {
            let mut coltype = rawc.coltype;
            if coltype != Jc::Nested {
                jtx.tf.colnames.push(rawc.name.clone().unwrap());
            }
            let (typid, typmod, coll, colexpr);
            match coltype {
                Jc::ForOrdinality => {
                    if ordinality_found {
                        return Err(self.pos(
                            error!(
                                sqlstate::SYNTAX_ERROR,
                                "only one FOR ORDINALITY column is allowed"
                            ),
                            rawc.location,
                        ));
                    }
                    ordinality_found = true;
                    colexpr = None;
                    typid = INT4;
                    typmod = -1;
                    coll = 0;
                }
                Jc::Nested => continue,
                Jc::Regular | Jc::Formatted | Jc::Exists => {
                    let tn = rawc.type_name.as_ref().unwrap();
                    if coltype == Jc::Regular {
                        let (t, _) = self.typename_type_id_and_mod(tn)?;
                        if self.is_composite_type(t)
                            || rawc.quotes != ast::JsonQuotes::Unspec
                            || rawc.wrapper != ast::JsonWrapper::Unspec
                        {
                            coltype = Jc::Formatted;
                        }
                    }
                    let name = rawc.name.clone().unwrap();
                    let path = match &rawc.pathspec {
                        Some(p) => p.string.clone(),
                        None => {
                            let mut s = String::from("$.");
                            types::json::lex::escape_json(&mut s, &name);
                            str_const(&s, -1)
                        }
                    };
                    let jfe = ast::JsonFuncExpr {
                        op: match coltype {
                            Jc::Regular => ast::JsonExprOp::Value,
                            Jc::Exists => ast::JsonExprOp::Exists,
                            _ => ast::JsonExprOp::Query,
                        },
                        column_name: Some(name),
                        context_item: ast::JsonValueExpr {
                            raw_expr: str_const("", -1),
                            format: ast::JsonFormat {
                                format_type: ast::JsonFormatType::Default,
                                encoding: ast::JsonEncoding::Default,
                                location: -1,
                            },
                        },
                        pathspec: path,
                        passing: jtx.jt.passing.clone(),
                        output: Some(ast::JsonOutput {
                            type_name: tn.clone(),
                            format: rawc.format.clone().expect("column format"),
                        }),
                        on_empty: rawc.on_empty.clone(),
                        on_error: rawc.on_error.clone(),
                        wrapper: rawc.wrapper,
                        quotes: rawc.quotes,
                        location: rawc.location,
                    };
                    let param = Expr::CaseTest(CaseTestExpr {
                        type_id: jtx.ctx_typ,
                        type_mod: -1,
                        collation: 0,
                    });
                    let mut e = self.with_kind(ExprKind::FromFunction, |ps| {
                        ps.transform_json_func_expr_ctx(&jfe, Some(param))
                    })?;
                    super::collate::assign_expr_collations(self.cx.cat, &mut e);
                    typid = e.typ();
                    typmod = e.typmod();
                    coll = e.collation();
                    colexpr = Some(e);
                }
            }
            jtx.tf.coltypes.push(typid);
            jtx.tf.coltypmods.push(typmod);
            jtx.tf.colcollations.push(coll);
            jtx.tf.colvalexprs.push(colexpr);
        }
        let (col_min, col_max) = if jtx.tf.colvalexprs.len() == col_min {
            (-1, -1)
        } else {
            (col_min as i32, jtx.tf.colvalexprs.len() as i32 - 1)
        };
        let child = self.transform_json_table_nested(jtx, columns)?;
        let path = {
            let ast::Node::AConst(ast::AConst {
                val: Some(ast::Value::String(s)),
                ..
            }) = &pathspec.string
            else {
                unreachable!("JSON_TABLE path is a string constant")
            };
            Const {
                consttype: JSONPATH,
                consttypmod: -1,
                constcollid: 0,
                constlen: -1,
                value: Some(Datum::from_bytes(types::jsonpath::jsonpath_in(s)?)),
                location: Loc(-1),
            }
        };
        Ok(JsonTablePlan::PathScan(JsonTablePathScan {
            path,
            name: pathspec.name.clone().unwrap_or_default(),
            error_on_error,
            child: child.map(Box::new),
            col_min,
            col_max,
        }))
    }

    /// `transformJsonTableNestedColumns`.
    fn transform_json_table_nested(
        &mut self,
        jtx: &mut Jtx,
        columns: &[ast::JsonTableColumn],
    ) -> Result<Option<JsonTablePlan>> {
        let mut plan: Option<JsonTablePlan> = None;
        for c in columns.iter().filter(|c| c.coltype == Jc::Nested) {
            let mut ps = c.pathspec.clone().unwrap();
            if ps.name.is_none() {
                ps.name = Some(jtx.gen_name());
            }
            let nested = self.transform_json_table_columns(jtx, &c.columns, &ps)?;
            plan = Some(match plan {
                Some(p) => JsonTablePlan::SiblingJoin(Box::new(p), Box::new(nested)),
                None => nested,
            });
        }
        Ok(plan)
    }
}

fn null_const() -> Const {
    Const {
        consttype: INT4,
        consttypmod: -1,
        constcollid: 0,
        constlen: 4,
        value: None,
        location: Loc(-1),
    }
}
