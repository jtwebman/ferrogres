//! CREATE TABLE ... (LIKE source [INCLUDING | EXCLUDING ...]): matches
//! src/backend/parser/parse_utilcmd.c `transformTableLikeClause` (the
//! columns, NOT NULL constraints, identity, comments of columns),
//! `expandTableLikeClause` (CHECK constraints, indexes, the comments that
//! need the new table) and `generateClonedIndexStmt`.
//!
//! Defaults are copied straight into the new column (stock adds them with
//! ALTER TABLE right after the table; the result is the same); generation
//! expressions are stored after the table exists ([`crate::generated`]).
//! Not here: STORAGE/COMPRESSION (no column can differ from its type's default yet).

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::nodes::out::node_to_string;
use crate::nodes::read::{string_to_list, string_to_node};
use catalog::{
    ACL_SELECT, ACL_USAGE, CatalogSnapshot, ColumnDef, NewCheck, PG_STATISTIC_EXT, PgIndex,
};
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{
    self, CREATE_TABLE_LIKE_COMMENTS, CREATE_TABLE_LIKE_COMPRESSION, CREATE_TABLE_LIKE_CONSTRAINTS,
    CREATE_TABLE_LIKE_DEFAULTS, CREATE_TABLE_LIKE_GENERATED, CREATE_TABLE_LIKE_IDENTITY,
    CREATE_TABLE_LIKE_INDEXES, CREATE_TABLE_LIKE_STATISTICS, CREATE_TABLE_LIKE_STORAGE, ObjectType,
    SortByDir, SortByNulls, TableLikeClause,
};
use storage::Oid;

const PG_CLASS: Oid = 1259;
const PG_TYPE: Oid = 1247;
const PG_CONSTRAINT: Oid = 2606;
const BOOL: Oid = 16;
const INDOPTION_DESC: i16 = 1;
const INDOPTION_NULLS_FIRST: i16 = 2;

/// A LIKE clause after `transformTableLikeClause`: what
/// [`expand`] needs once the new table exists.
pub(crate) struct Like {
    pub columns: Vec<ColumnDef>,
    relid: Oid,
    options: u32,
    /// `(column name, comment)` of the columns to give comments.
    col_comments: Vec<(String, String)>,
    /// `(not-null constraint name, comment)`.
    nn_comments: Vec<(String, String)>,
    /// INCLUDING GENERATED: `(column, source table, source's adbin)`.
    pub gens: Vec<(String, Oid, String)>,
    /// Columns whose NOT NULL constraint is NO INHERIT in the source.
    pub noinherit_nn: Vec<String>,
}

/// Whether the clause copies identity columns.
pub(crate) fn wants_identity(l: &TableLikeClause) -> bool {
    l.options & CREATE_TABLE_LIKE_IDENTITY != 0
}

/// The relation a LIKE clause names (`relation_openrv`), if it exists.
fn source(cx: &Cx, l: &TableLikeClause, missing_ok: bool) -> Result<Option<Oid>> {
    let rv = &l.relation;
    cx.cat
        .range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            missing_ok,
        )
        .map_err(|e| cx.pos(e, rv.location))
}

/// The identity columns a LIKE ... INCLUDING IDENTITY copies, for
/// `generateSerialExtraStmts`: `(column, type, sequence options, attidentity)`.
#[allow(clippy::type_complexity)]
pub(crate) fn identity_columns(
    cx: &Cx,
    ctx: &QueryCtx,
    l: &TableLikeClause,
) -> Result<Vec<(String, Oid, Vec<ast::DefElem>, u8)>> {
    let mut out = Vec::new();
    let Some(relid) = source(cx, l, true)? else {
        return Ok(out);
    };
    for a in cx.cat.columns(relid) {
        if a.attisdropped || a.attidentity == 0 {
            continue;
        }
        let Some(seq) = cx.cat.identity_sequence(relid, a.attnum) else {
            continue;
        };
        let f = crate::seqcmds::catalog_form(cx.cat, ctx, seq)?;
        let float = |n: &str, v: i64| ast::DefElem {
            defnamespace: None,
            defname: n.into(),
            arg: Some(ast::Node::Float(v.to_string())),
            defaction: ast::DefElemAction::Unspec,
            location: -1,
        };
        // sequence_options
        out.push((
            a.attname.clone(),
            a.atttypid,
            vec![
                float("cache", f.seqcache),
                ast::DefElem {
                    defnamespace: None,
                    defname: "cycle".into(),
                    arg: Some(ast::Node::Boolean(f.seqcycle)),
                    defaction: ast::DefElemAction::Unspec,
                    location: -1,
                },
                float("increment", f.seqincrement),
                float("maxvalue", f.seqmax),
                float("minvalue", f.seqmin),
                float("start", f.seqstart),
            ],
            a.attidentity,
        ));
    }
    Ok(out)
}

/// `transformTableLikeClause`.
pub(crate) fn transform(
    cx: &Cx,
    ctx: &QueryCtx,
    l: &TableLikeClause,
    isforeign: bool,
) -> Result<Like> {
    let cat = cx.cat;
    let relid = source(cx, l, false)?.unwrap();
    let rel = cat.rel(relid).unwrap();
    if !matches!(rel.relkind, b'r' | b'v' | b'm' | b'c' | b'f' | b'p') {
        return Err(cx.pos(
            error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "relation \"%s\" is invalid in LIKE clause", &rel.relname
            )
            .detail(crate::tablecmds::relkind_detail(rel.relkind), vec![]),
            l.relation.location,
        ));
    }
    // privileges
    if rel.relkind == b'c' {
        if !ctx.superuser && !cat.object_aclcheck(PG_TYPE, rel.reltype, ctx.role, ACL_USAGE) {
            return Err(crate::aclchk::aclcheck_error(
                ObjectType::Type,
                &rel.relname,
            ));
        }
    } else {
        crate::aclchk::check_rel(ctx, relid, ACL_SELECT)?;
    }
    let opts = l.options;
    // NOT NULL constraints keep their names, whatever the options.
    let not_nulls: Vec<(&str, i16, Oid)> = cat
        .constraints_of(relid)
        .filter(|c| c.contype == b'n' && c.contypid == 0)
        .filter_map(|c| {
            Some((
                c.conname.as_str(),
                c.conkey.as_ref()?.first().copied()?,
                c.oid,
            ))
        })
        .collect();
    let mut like = Like {
        columns: Vec::new(),
        relid,
        options: opts,
        col_comments: Vec::new(),
        nn_comments: Vec::new(),
        gens: Vec::new(),
        noinherit_nn: Vec::new(),
    };
    for a in cat.columns(relid) {
        if a.attisdropped {
            continue;
        }
        let nn = not_nulls.iter().find(|n| n.1 == a.attnum);
        if nn.is_some_and(|n| {
            cat.constraints_of(relid)
                .any(|c| c.oid == n.2 && c.connoinherit)
        }) {
            like.noinherit_nn.push(a.attname.clone());
        }
        let mut col = ColumnDef {
            name: a.attname.clone(),
            typid: a.atttypid,
            typmod: a.atttypmod,
            ndims: 0,
            collation: Some(a.attcollation),
            not_null: nn.is_some(),
            not_null_name: nn.map(|n| n.0.to_string()),
            default_deps: Vec::new(),
            generated: 0,
            default: None,
            inhcount: 0,
            is_local: true,
            compression: 0,
            storage: 0,
            storage_clause: 0,
        };
        // expandTableLikeClause: INCLUDING STORAGE / COMPRESSION
        if opts & CREATE_TABLE_LIKE_STORAGE != 0 && !isforeign {
            col.storage = a.attstorage;
        }
        if opts & CREATE_TABLE_LIKE_COMPRESSION != 0 && !isforeign {
            col.compression = a.attcompression;
        }
        if a.atthasdef && a.attgenerated != 0 {
            if opts & CREATE_TABLE_LIKE_GENERATED != 0
                && let Some(d) = cat.attrdef(relid, a.attnum)
            {
                col.generated = a.attgenerated;
                like.gens.push((a.attname.clone(), relid, d.adbin.clone()));
            }
        } else if a.atthasdef
            && opts & CREATE_TABLE_LIKE_DEFAULTS != 0
            && let Some(d) = cat.attrdef(relid, a.attnum)
        {
            col.default = Some(d.adbin.clone());
            col.default_deps = crate::utility::expr_references(cat, &string_to_node(&d.adbin)?)?;
            // matches src/backend/commands/tablecmds.c ATExecCookedColumnDefault
            crate::aclchk::check_usage_on_types(ctx, cat, &col.default_deps)?;
        }
        if opts & CREATE_TABLE_LIKE_COMMENTS != 0
            && let Some(c) = cat.get_comment(ctx.xact, PG_CLASS, relid, a.attnum as i32)?
        {
            like.col_comments.push((a.attname.clone(), c));
        }
        like.columns.push(col);
    }
    if opts & CREATE_TABLE_LIKE_COMMENTS != 0 {
        for (name, _, oid) in &not_nulls {
            if let Some(c) = cat.get_comment(ctx.xact, PG_CONSTRAINT, *oid, 0)? {
                like.nn_comments.push((name.to_string(), c));
            }
        }
    }
    Ok(like)
}

/// The new table's column numbers for the source's: `attmap`.
fn attmap(cat: &CatalogSnapshot, src: Oid, new: Oid) -> Vec<i16> {
    cat.attributes(src)
        .iter()
        .filter(|a| a.attnum > 0)
        .map(|a| {
            if a.attisdropped {
                0
            } else {
                cat.attribute_by_name(new, &a.attname)
                    .map_or(0, |n| n.attnum)
            }
        })
        .collect()
}

fn whole_row(e: PgError, detail: String) -> PgError {
    let _ = e;
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "cannot convert whole-row table reference"
    )
    .detail("%s", errors::args![detail])
}

/// `expandTableLikeClause`: the CHECK constraints and indexes, once table
/// `new` exists in `snap`.
pub(crate) fn expand(
    cx: &Cx,
    ctx: &QueryCtx,
    mut snap: CatalogSnapshot,
    new: Oid,
    like: &Like,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let src = like.relid;
    let opts = like.options;
    let map = attmap(&snap, src, new);
    let srcname = snap.rel(src).unwrap().relname.clone();
    let new_rv = crate::constraints::rangevar_of(&snap, new);
    fn sub<'a>(cx: &Cx<'a>, snap: &'a CatalogSnapshot) -> Cx<'a> {
        Cx {
            cat: snap,
            sp: cx.sp,
            sql: cx.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
            dt: cx.dt,
        }
    }
    if opts & CREATE_TABLE_LIKE_CONSTRAINTS != 0 {
        let mut checks: Vec<_> = snap
            .constraints_of(src)
            .filter(|c| c.contype == b'c' && c.contypid == 0)
            .cloned()
            .collect();
        // the relcache keeps them sorted by name
        checks.sort_by(|a, b| a.conname.cmp(&b.conname));
        for c in checks {
            let mut e = string_to_node(c.conbin.as_deref().unwrap_or_default())?;
            if crate::inherit::map_attnos(&mut e, &map) {
                return Err(whole_row(
                    error!(sqlstate::FEATURE_NOT_SUPPORTED, "x"),
                    format!(
                        "Constraint \"{}\" contains a whole-row reference to table \"{}\".",
                        c.conname, srcname
                    ),
                ));
            }
            // matches src/backend/parser/parse_utilcmd.c expandTableLikeClause
            let mut refs = crate::utility::expr_references(&snap, &e)?;
            refs.push((catalog::PG_TYPE_RELID, e.typ(), 0));
            crate::aclchk::check_usage_on_types(ctx, &snap, &refs)?;
            let k = crate::constraints::describe(&snap, new, e)?;
            // AddRelationNewConstraints with allow_merge: an inherited check of
            // the same name and expression is merged.
            let ac = ast::Constraint {
                conname: Some(c.conname.clone()),
                is_enforced: c.conenforced,
                initially_valid: c.conenforced,
                is_no_inherit: c.connoinherit,
                ..Default::default()
            };
            let cooked = crate::constraints::Cooked {
                expr: k.expr.clone(),
                conbin: k.conbin.clone(),
                conkey: k.conkey.clone(),
                deps: k.deps.clone(),
            };
            let merged = crate::constraints::merge_existing(
                ctx,
                &snap,
                new,
                &c.conname,
                &cooked,
                (true, true),
                &ac,
            )?;
            if let Some(next) = merged {
                snap = next;
            } else {
                if c.connoinherit && snap.rel(new).is_some_and(|r| r.relkind == b'p') {
                    return Err(error!(
                        sqlstate::INVALID_TABLE_DEFINITION,
                        "cannot add NO INHERIT constraint to partitioned table \"%s\"",
                        &new_rv.relname
                    ));
                }
                let chk = NewCheck {
                    name: c.conname.clone(),
                    conbin: k.conbin,
                    conkey: k.conkey,
                    deps: k.deps,
                    is_local: true,
                    inhcount: 0,
                    no_inherit: c.connoinherit,
                    enforced: c.conenforced,
                    // sic: initially_valid = enforced
                    validated: c.conenforced,
                };
                snap = snap.add_check(ctx.xact, new, &chk)?;
                ctx.xact.command_counter_increment()?;
            }
            if opts & CREATE_TABLE_LIKE_COMMENTS != 0
                && let Some(text) = snap.get_comment(ctx.xact, PG_CONSTRAINT, c.oid, 0)?
                && let Some(nc) = snap.constraints_of(new).find(|k| k.conname == c.conname)
            {
                snap.set_comment(ctx.xact, PG_CONSTRAINT, nc.oid, 0, Some(&text))?;
            }
        }
    }
    if opts & CREATE_TABLE_LIKE_INDEXES != 0
        && snap.rel(src).is_some_and(|r| r.relhasindex)
        && snap.rel(new).is_some_and(|r| r.relkind != b'f')
    {
        let mut indexes: Vec<PgIndex> = snap.indexes_of(src).cloned().collect();
        indexes.sort_by_key(|i| i.indexrelid);
        for ix in indexes {
            let (stmt, cooked) = clone_index(cx, &snap, &ix, &map, &new_rv)?;
            let before: Vec<Oid> = snap.indexes_of(new).map(|i| i.indexrelid).collect();
            let pcx = sub(cx, &snap);
            let made = crate::indexcmds::define_index_with(
                &pcx,
                &stmt,
                ctx,
                notices,
                true,
                Some(&cooked),
                true,
                true,
            )?;
            if let Some(n) = made {
                snap = n;
            }
            if opts & CREATE_TABLE_LIKE_COMMENTS != 0
                && let Some(text) = snap.get_comment(ctx.xact, PG_CLASS, ix.indexrelid, 0)?
                && let Some(newix) = snap
                    .indexes_of(new)
                    .find(|i| !before.contains(&i.indexrelid))
            {
                snap.set_comment(ctx.xact, PG_CLASS, newix.indexrelid, 0, Some(&text))?;
            }
            ctx.xact.command_counter_increment()?;
        }
    }
    if opts & CREATE_TABLE_LIKE_STATISTICS != 0 {
        for st in snap
            .statexts_of(src)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
        {
            let mut stmt = clone_statistics(&snap, &st, new, &map, &new_rv)?;
            if opts & CREATE_TABLE_LIKE_COMMENTS != 0 {
                stmt.0.stxcomment = snap.get_comment(ctx.xact, PG_STATISTIC_EXT, st.oid, 0)?;
            }
            let pcx = sub(cx, &snap);
            let made = crate::statscmds::create_statistics_as(
                &pcx,
                ctx,
                &stmt.0,
                notices,
                Some(stmt.1),
                None,
            )?;
            if let Some(n) = made {
                snap = n;
            }
            ctx.xact.command_counter_increment()?;
        }
    }
    Ok(snap)
}

/// `generateClonedExtStatsStmt`: a CREATE STATISTICS of `st` on the new
/// table, with the expressions already mapped to its columns.
fn clone_statistics(
    snap: &CatalogSnapshot,
    st: &catalog::PgStatisticExt,
    new: Oid,
    map: &[i16],
    new_rv: &ast::RangeVar,
) -> Result<(ast::CreateStatsStmt, Vec<Option<crate::nodes::Expr>>)> {
    let mut stat_types = Vec::new();
    for k in &st.stxkind {
        match k {
            b'd' => stat_types.push("ndistinct".to_string()),
            b'f' => stat_types.push("dependencies".to_string()),
            b'm' => stat_types.push("mcv".to_string()),
            _ => {}
        }
    }
    let mut exprs = Vec::new();
    let mut cooked = Vec::new();
    for &k in &st.stxkeys {
        let name = snap
            .attribute(new, map[k as usize - 1])
            .map(|a| a.attname.clone());
        exprs.push(ast::StatsElem { name, expr: None });
        cooked.push(None);
    }
    if let Some(s) = &st.stxexprs {
        for mut e in string_to_list(s)? {
            crate::inherit::map_attnos(&mut e, map);
            exprs.push(ast::StatsElem {
                name: None,
                expr: None,
            });
            cooked.push(Some(e));
        }
    }
    let stmt = ast::CreateStatsStmt {
        defnames: Vec::new(),
        stat_types,
        exprs,
        relations: vec![ast::TableRef::RangeVar(new_rv.clone())],
        stxcomment: None,
        transformed: true,
        if_not_exists: false,
    };
    Ok((stmt, cooked))
}

/// The comments of the copied columns and NOT NULL constraints (stock's
/// `cxt->alist`, run after the table).
pub(crate) fn comments(
    ctx: &QueryCtx,
    snap: &CatalogSnapshot,
    new: Oid,
    like: &Like,
) -> Result<()> {
    for (col, text) in &like.col_comments {
        if let Some(a) = snap.attribute_by_name(new, col) {
            snap.set_comment(ctx.xact, PG_CLASS, new, a.attnum as i32, Some(text))?;
        }
    }
    for (name, text) in &like.nn_comments {
        if let Some(c) = snap.constraints_of(new).find(|c| &c.conname == name) {
            snap.set_comment(ctx.xact, PG_CONSTRAINT, c.oid, 0, Some(text))?;
        }
    }
    Ok(())
}

/// `get_collation`: the explicit name, if not the type's default.
fn get_collation(cat: &CatalogSnapshot, coll: Oid, typ: Oid) -> Vec<String> {
    if coll == 0 || coll == cat.typ(typ).map_or(0, |t| t.typcollation) {
        return Vec::new();
    }
    match cat.collation(coll) {
        Some(c) => vec![
            cat.namespace(c.collnamespace)
                .map_or(String::new(), |n| n.nspname.clone()),
            c.collname.clone(),
        ],
        None => Vec::new(),
    }
}

/// `get_opclass`: the explicit name, if not the default for the type.
fn get_opclass(cat: &CatalogSnapshot, opclass: Oid, typ: Oid, am: Oid) -> Result<Vec<String>> {
    if cat.default_opclass(typ, am)? == Some(opclass) {
        return Ok(Vec::new());
    }
    Ok(match cat.opclass(opclass) {
        Some(c) => vec![
            cat.namespace(c.opcnamespace)
                .map_or(String::new(), |n| n.nspname.clone()),
            c.opcname.clone(),
        ],
        None => Vec::new(),
    })
}

/// `generateClonedIndexStmt`: a CREATE INDEX of `ix` on the new table,
/// with its expressions already cooked.
fn clone_index(
    cx: &Cx,
    cat: &CatalogSnapshot,
    ix: &PgIndex,
    map: &[i16],
    new_rv: &ast::RangeVar,
) -> Result<(ast::IndexStmt, crate::indexcmds::CookedIndex)> {
    let _ = cx;
    let irel = cat.rel(ix.indexrelid).unwrap();
    let am = irel.relam;
    let iname = irel.relname.clone();
    let mut stmt = ast::IndexStmt {
        idxname: None,
        relation: Some(new_rv.clone()),
        access_method: cat.am(am).map(|a| a.amname.clone()),
        table_space: None,
        index_params: Vec::new(),
        index_including_params: Vec::new(),
        options: Vec::new(),
        where_clause: None,
        exclude_op_names: Vec::new(),
        idxcomment: None,
        unique: ix.indisunique,
        nulls_not_distinct: ix.indnullsnotdistinct,
        primary: ix.indisprimary,
        isconstraint: false,
        iswithoutoverlaps: false,
        deferrable: false,
        initdeferred: false,
        transformed: true,
        concurrent: false,
        if_not_exists: false,
        reset_default_tblspc: false,
    };
    if (ix.indisprimary || ix.indisunique || ix.indisexclusion)
        && let Some(c) = cat
            .constraints_of(ix.indrelid)
            .find(|c| c.conindid == ix.indexrelid && matches!(c.contype, b'p' | b'u' | b'x'))
    {
        stmt.isconstraint = true;
        stmt.deferrable = c.condeferrable;
        stmt.initdeferred = c.condeferred;
        if c.contype == b'x' {
            stmt.exclude_op_names = (c.conexclop.iter().flatten())
                .map(|&op| {
                    let o = cat.oper(op);
                    vec![
                        o.and_then(|o| cat.namespace(o.oprnamespace))
                            .map_or(String::new(), |n| n.nspname.clone()),
                        o.map_or(String::new(), |o| o.oprname.clone()),
                    ]
                })
                .collect();
        }
        stmt.iswithoutoverlaps = c.conperiod;
    }
    let mut exprs = match &ix.indexprs {
        Some(s) => string_to_list(s)?.into_iter(),
        None => Vec::new().into_iter(),
    };
    let mut cooked = crate::indexcmds::CookedIndex {
        exprs: Vec::new(),
        pred: None,
    };
    let icols = cat.columns(ix.indexrelid);
    let whole = |detail: &str| {
        whole_row(
            error!(sqlstate::FEATURE_NOT_SUPPORTED, "x"),
            detail.to_string(),
        )
    };
    for (k, &attnum) in ix.indkey.iter().enumerate() {
        let colname = icols.get(k).map(|a| a.attname.clone());
        let key = k < ix.indnkeyatts as usize;
        let mut elem = ast::IndexElem {
            indexcolname: colname,
            location: -1,
            ..Default::default()
        };
        let keytyp;
        if attnum > 0 {
            let a = cat.attribute(ix.indrelid, attnum).unwrap();
            elem.name = Some(a.attname.clone());
            keytyp = a.atttypid;
        } else {
            if !key {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "expressions are not supported in included columns"
                ));
            }
            let mut e = exprs.next().expect("too few entries in indexprs list");
            if crate::inherit::map_attnos(&mut e, map) {
                return Err(whole(&format!(
                    "Index \"{iname}\" contains a whole-row table reference."
                )));
            }
            keytyp = e.typ();
            elem.expr = Some(ast::Node::AStar);
            cooked.exprs.push(e);
        }
        if key {
            elem.collation = get_collation(cat, ix.indcollation[k], keytyp);
            elem.opclass = get_opclass(cat, ix.indclass[k], keytyp, am)?;
            if let Some(ao) = icols.get(k).and_then(|a| a.attoptions.as_ref()) {
                elem.opclassopts = ao
                    .iter()
                    .map(|o| {
                        let (n, v) = o.split_once('=').unwrap_or((o, "true"));
                        ast::DefElem {
                            defnamespace: None,
                            defname: n.into(),
                            arg: Some(ast::Node::String(v.into())),
                            defaction: ast::DefElemAction::Unspec,
                            location: -1,
                        }
                    })
                    .collect();
            }
            let opt = ix.indoption.get(k).copied().unwrap_or(0);
            if opt & INDOPTION_DESC != 0 {
                elem.ordering = SortByDir::Desc;
                if opt & INDOPTION_NULLS_FIRST == 0 {
                    elem.nulls_ordering = SortByNulls::Last;
                }
            } else if opt & INDOPTION_NULLS_FIRST != 0 {
                elem.nulls_ordering = SortByNulls::First;
            }
            stmt.index_params.push(elem);
        } else {
            stmt.index_including_params.push(elem);
        }
    }
    if let Some(opts) = &irel.reloptions {
        stmt.options = opts
            .iter()
            .map(|o| {
                let (n, v) = o.split_once('=').unwrap_or((o, "true"));
                ast::DefElem {
                    defnamespace: None,
                    defname: n.into(),
                    arg: Some(ast::Node::String(v.into())),
                    defaction: ast::DefElemAction::Unspec,
                    location: -1,
                }
            })
            .collect();
    }
    if let Some(p) = &ix.indpred {
        let mut e = string_to_node(p)?;
        if crate::inherit::map_attnos(&mut e, map) {
            return Err(whole(&format!(
                "Index \"{iname}\" contains a whole-row table reference."
            )));
        }
        stmt.where_clause = Some(ast::Node::AStar);
        cooked.pred = Some(e);
    }
    let _ = (node_to_string, BOOL);
    Ok((stmt, cooked))
}
