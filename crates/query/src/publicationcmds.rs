//! Publications (src/backend/commands/publicationcmds.c, catalog/pg_publication.c,
//! the publication parts of utils/cache/relcache.c and
//! executor/execReplication.c `CheckCmdReplicaIdentity`): CREATE/ALTER/DROP
//! PUBLICATION, ALTER ... RENAME / OWNER TO, the row filter and column list
//! rules, and the replica identity check UPDATE and DELETE run on published
//! tables. There is no logical decoding; this is the catalog side. Rows are
//! written by `catalog::publication`.

use crate::QueryCtx;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::{Cx, ExprKind, ParseState};
use crate::basetype::{def_get_boolean, def_get_string};
use crate::nodes::{CmdType, Expr, walk_expr};
use crate::utility::UtilityResult;
use catalog::{
    CatalogSnapshot, ObjAddr, PG_PUBLICATION, PG_PUBLICATION_NAMESPACE, PG_PUBLICATION_REL,
    PgClass, PgPublication, PubFlags,
};
use errors::{Arg, Msg, PgError, Result, args, error, sqlstate};
use parser::ast::{
    self, DefElem, DropBehavior, Node, ObjectType, PublicationObjSpecType, PublicationTable, Stmt,
};
use std::collections::BTreeSet;
use storage::Oid;
use storage::xact::FIRST_NORMAL_OBJECT_ID;

const GENCOLS_NONE: u8 = b'n';
const GENCOLS_STORED: u8 = b's';

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreatePublication(_) | Stmt::AlterPublication(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Publication,
        Stmt::Rename(r) => r.rename_type == ObjectType::Publication,
        Stmt::AlterOwner(a) => a.object_type == ObjectType::Publication,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreatePublication(_) => "CREATE PUBLICATION",
        Stmt::Drop(_) => "DROP PUBLICATION",
        _ => "ALTER PUBLICATION",
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
        ));
    }
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::CreatePublication(s) => Some(create_publication(&cx, ctx, s, &mut notices)?),
        Stmt::AlterPublication(s) => Some(alter_publication(&cx, ctx, s, &mut notices)?),
        Stmt::Drop(d) => drop_publications(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename(&cx, ctx, r)?),
        Stmt::AlterOwner(a) => alter_owner(&cx, ctx, a)?,
        _ => unreachable!(),
    };
    ctx.xact.command_counter_increment()?;
    notices.extend(cx.warnings.take());
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

fn notice(msg: &'static str, args: Vec<Arg>) -> PgError {
    PgError::new(
        errors::Severity::Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        msg,
        args,
    )
}

fn pub_missing(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "publication \"%s\" does not exist", name
    )
}

// --- catalog queries (pg_publication.c) --------------------------------------------

/// `PublicationPartOpt`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PartOpt {
    Root,
    Leaf,
    All,
}

/// `is_publishable_class`.
pub(crate) fn is_publishable_class(r: &PgClass) -> bool {
    matches!(r.relkind, b'r' | b'p' | b'S')
        && r.relpersistence == b'p'
        && r.oid >= FIRST_NORMAL_OBJECT_ID
}

/// `GetPubPartitionOptionRelations` for one relation.
fn part_option_relations(cat: &CatalogSnapshot, relid: Oid, opt: PartOpt) -> Vec<Oid> {
    if cat.rel(relid).is_some_and(|r| r.relkind == b'p') && opt != PartOpt::Root {
        let all = cat.find_all_inheritors(relid);
        if opt == PartOpt::All {
            all
        } else {
            (all.into_iter())
                .filter(|&o| cat.rel(o).is_some_and(|r| r.relkind != b'p'))
                .collect()
        }
    } else {
        vec![relid]
    }
}

/// `get_publication_relations`: sorted, without duplicates.
fn publication_relations(
    cat: &CatalogSnapshot,
    pubid: Oid,
    opt: PartOpt,
    except: bool,
) -> Vec<Oid> {
    let mut out = Vec::new();
    for r in &cat.rows.publication_rel {
        if r.prpubid == pubid && r.prexcept == except {
            out.extend(part_option_relations(cat, r.prrelid, opt));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// `GetIncludedPublicationRelations`.
pub(crate) fn included_relations(cat: &CatalogSnapshot, pubid: Oid, opt: PartOpt) -> Vec<Oid> {
    publication_relations(cat, pubid, opt, false)
}

/// `GetExcludedPublicationTables`.
pub(crate) fn excluded_relations(cat: &CatalogSnapshot, pubid: Oid, opt: PartOpt) -> Vec<Oid> {
    publication_relations(cat, pubid, opt, true)
}

/// `GetAllPublicationRelations`.
pub(crate) fn all_publication_relations(
    cat: &CatalogSnapshot,
    pubid: Oid,
    relkind: u8,
    viaroot: bool,
) -> Vec<Oid> {
    let except = if relkind == b'r' {
        excluded_relations(
            cat,
            pubid,
            if viaroot {
                PartOpt::Root
            } else {
                PartOpt::Leaf
            },
        )
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for r in &cat.rows.class {
        if r.relkind == relkind
            && is_publishable_class(r)
            && !(r.relispartition && viaroot)
            && !except.contains(&r.oid)
        {
            out.push(r.oid);
        }
    }
    if viaroot {
        for r in &cat.rows.class {
            if r.relkind == b'p'
                && is_publishable_class(r)
                && !r.relispartition
                && !except.contains(&r.oid)
            {
                out.push(r.oid);
            }
        }
    }
    out
}

/// `GetPublicationSchemas`.
pub(crate) fn publication_schemas(cat: &CatalogSnapshot, pubid: Oid) -> Vec<Oid> {
    (cat.rows.publication_namespace.iter())
        .filter(|p| p.pnpubid == pubid)
        .map(|p| p.pnnspid)
        .collect()
}

/// `GetSchemaPublicationRelations`.
fn schema_relations(cat: &CatalogSnapshot, schemaid: Oid, opt: PartOpt) -> Vec<Oid> {
    let mut out: Vec<Oid> = Vec::new();
    for r in &cat.rows.class {
        if r.relnamespace != schemaid || !is_publishable_class(r) {
            continue;
        }
        match r.relkind {
            b'r' => out.push(r.oid),
            b'p' => {
                for o in part_option_relations(cat, r.oid, opt) {
                    if !out.contains(&o) {
                        out.push(o);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// `GetAllSchemaPublicationRelations`.
pub(crate) fn all_schema_relations(cat: &CatalogSnapshot, pubid: Oid, opt: PartOpt) -> Vec<Oid> {
    (publication_schemas(cat, pubid).into_iter())
        .flat_map(|s| schema_relations(cat, s, opt))
        .collect()
}

/// `get_relation_publications`.
pub(crate) fn relation_publications(cat: &CatalogSnapshot, relid: Oid, except: bool) -> Vec<Oid> {
    (cat.rows.publication_rel.iter())
        .filter(|r| r.prrelid == relid && r.prexcept == except)
        .map(|r| r.prpubid)
        .collect()
}

/// `GetSchemaPublications`.
pub(crate) fn schema_publications(cat: &CatalogSnapshot, nsp: Oid) -> Vec<Oid> {
    (cat.rows.publication_namespace.iter())
        .filter(|p| p.pnnspid == nsp)
        .map(|p| p.pnpubid)
        .collect()
}

/// `is_schema_publication`.
fn is_schema_publication(cat: &CatalogSnapshot, pubid: Oid) -> bool {
    (cat.rows.publication_namespace.iter()).any(|p| p.pnpubid == pubid)
}

/// `is_table_publication`.
fn is_table_publication(cat: &CatalogSnapshot, pubid: Oid) -> bool {
    (cat.rows.publication_rel.iter()).any(|r| r.prpubid == pubid && !r.prexcept)
}

/// `GetTopMostAncestorInPublication`: the topmost ancestor (the list's
/// last, since it is ordered parent first) published by `pubid`, and its level.
pub(crate) fn topmost_ancestor_in_publication(
    cat: &CatalogSnapshot,
    pubid: Oid,
    ancestors: &[Oid],
) -> Option<(Oid, usize)> {
    let mut top = None;
    for (i, &a) in ancestors.iter().enumerate() {
        let nsp = cat.rel(a).map_or(0, |r| r.relnamespace);
        if relation_publications(cat, a, false).contains(&pubid)
            || schema_publications(cat, nsp).contains(&pubid)
        {
            top = Some((a, i + 1));
        }
    }
    top
}

/// `is_table_publishable_in_publication`.
pub(crate) fn table_publishable_in(cat: &CatalogSnapshot, relid: Oid, p: &PgPublication) -> bool {
    let Some(rel) = cat.rel(relid) else {
        return false;
    };
    if !p.pubviaroot && rel.relkind == b'p' {
        return false;
    }
    let ancestors = if rel.relispartition {
        cat.partition_ancestors(relid)
    } else {
        Vec::new()
    };
    if p.puballtables {
        if p.pubviaroot && rel.relispartition {
            return false;
        }
        let top = ancestors.last().copied().unwrap_or(relid);
        return cat.publication_rel(top, p.oid).is_none();
    }
    if rel.relispartition && topmost_ancestor_in_publication(cat, p.oid, &ancestors).is_some() {
        return !p.pubviaroot;
    }
    cat.publication_rel(relid, p.oid).is_some()
        || cat.publication_namespace(rel.relnamespace, p.oid).is_some()
}

// --- the replica identity check ---------------------------------------------------

/// The columns of the REPLICA IDENTITY index
/// (`RelationGetIndexAttrBitmap(INDEX_ATTR_BITMAP_IDENTITY_KEY)`).
pub(crate) fn identity_key_attrs(cat: &CatalogSnapshot, rel: &PgClass) -> BTreeSet<i16> {
    let idx = cat.indexes_of(rel.oid).find(|i| match rel.relreplident {
        b'd' => i.indisprimary && i.indisvalid && i.indimmediate,
        b'i' => i.indisreplident && i.indisvalid && i.indimmediate && i.indislive,
        _ => false,
    });
    idx.map(|i| {
        (i.indkey.iter().take(i.indnkeyatts.max(0) as usize))
            .copied()
            .filter(|&a| a != 0)
            .collect()
    })
    .unwrap_or_default()
}

/// `RelationGetReplicaIndex` is valid.
fn has_replica_index(cat: &CatalogSnapshot, rel: &PgClass) -> bool {
    cat.indexes_of(rel.oid).any(|i| match rel.relreplident {
        b'd' => i.indisprimary && i.indisvalid && i.indimmediate,
        b'i' => i.indisreplident && i.indisvalid && i.indimmediate && i.indislive,
        _ => false,
    })
}

/// `pub_rf_contains_invalid_column`.
fn rf_contains_invalid_column(
    cat: &CatalogSnapshot,
    pubid: Oid,
    rel: &PgClass,
    ancestors: &[Oid],
    pubviaroot: bool,
) -> bool {
    if rel.relreplident == b'f' {
        return false;
    }
    let mut publish_as = rel.oid;
    if pubviaroot && rel.relispartition {
        publish_as =
            topmost_ancestor_in_publication(cat, pubid, ancestors).map_or(rel.oid, |t| t.0);
    }
    let Some(qual) = cat
        .publication_rel(publish_as, pubid)
        .and_then(|r| r.prqual.as_ref())
    else {
        return false;
    };
    let Ok(e) = crate::nodes::read::string_to_node(qual) else {
        return false;
    };
    let ident = identity_key_attrs(cat, rel);
    let mut invalid = false;
    walk_expr(&e, 0, &mut |n, _| {
        if let Expr::Var(v) = n {
            let mut attnum = v.varattno;
            if pubviaroot {
                // the parent's column in the child
                attnum = (cat.columns(publish_as).iter())
                    .find(|a| a.attnum == attnum)
                    .and_then(|a| cat.attribute_by_name(rel.oid, &a.attname))
                    .map_or(0, |a| a.attnum);
            }
            if !ident.contains(&attnum) {
                invalid = true;
            }
        }
        true
    });
    invalid
}

/// `check_and_fetch_column_list`.
fn column_list(cat: &CatalogSnapshot, p: &PgPublication, relid: Oid) -> Option<BTreeSet<i16>> {
    if p.puballtables {
        return None;
    }
    let r = cat.publication_rel(relid, p.oid)?;
    r.prattrs.as_ref().map(|a| a.iter().copied().collect())
}

/// `pub_contains_invalid_column`: `(invalid_column_list, invalid_gen_col)`.
fn contains_invalid_column(
    cat: &CatalogSnapshot,
    p: &PgPublication,
    rel: &PgClass,
    ancestors: &[Oid],
) -> (bool, bool) {
    let mut invalid_cols = false;
    let mut invalid_gen = false;
    let mut publish_as = rel.oid;
    if p.pubviaroot && rel.relispartition {
        publish_as =
            topmost_ancestor_in_publication(cat, p.oid, ancestors).map_or(rel.oid, |t| t.0);
    }
    let columns = column_list(cat, p, publish_as);
    let atts = cat.columns(rel.oid);
    if rel.relreplident == b'f' {
        invalid_cols = columns.is_some();
        let live = || atts.iter().filter(|a| a.attnum > 0 && !a.attisdropped);
        if p.pubgencols != GENCOLS_STORED && live().any(|a| a.attgenerated == b's') {
            invalid_gen = true;
        }
        if live().any(|a| a.attgenerated == b'v') {
            invalid_gen = true;
        }
        if invalid_gen && invalid_cols {
            return (true, true);
        }
    }
    for attnum in identity_key_attrs(cat, rel) {
        let Some(att) = atts.iter().find(|a| a.attnum == attnum) else {
            continue;
        };
        let Some(columns) = &columns else {
            if att.attgenerated == b's' && p.pubgencols != GENCOLS_STORED {
                invalid_gen = true;
                break;
            }
            if att.attgenerated == b'v' {
                invalid_gen = true;
                break;
            }
            continue;
        };
        let mut a = attnum;
        if p.pubviaroot {
            a = cat
                .attribute_by_name(publish_as, &att.attname)
                .map_or(0, |x| x.attnum);
        }
        invalid_cols |= !columns.contains(&a);
        if invalid_cols && invalid_gen {
            break;
        }
    }
    (invalid_cols, invalid_gen)
}

/// `PublicationDesc`.
struct PubDesc {
    update: bool,
    delete: bool,
    rf_ok: (bool, bool),
    cols_ok: (bool, bool),
    gencols_ok: (bool, bool),
}

/// `RelationBuildPublicationDesc`.
fn build_pubdesc(cat: &CatalogSnapshot, rel: &PgClass) -> PubDesc {
    let mut d = PubDesc {
        update: false,
        delete: false,
        rf_ok: (true, true),
        cols_ok: (true, true),
        gencols_ok: (true, true),
    };
    if cat.rows.publication.is_empty() || !is_publishable_class(rel) {
        return d;
    }
    let mut pubs = relation_publications(cat, rel.oid, false);
    let merge = |pubs: &mut Vec<Oid>, add: Vec<Oid>| {
        for p in add {
            if !pubs.contains(&p) {
                pubs.push(p);
            }
        }
    };
    merge(&mut pubs, schema_publications(cat, rel.relnamespace));
    let ancestors = if rel.relispartition {
        cat.partition_ancestors(rel.oid)
    } else {
        Vec::new()
    };
    let except_of = ancestors.last().copied().unwrap_or(rel.oid);
    for &a in &ancestors {
        merge(&mut pubs, relation_publications(cat, a, false));
        let nsp = cat.rel(a).map_or(0, |r| r.relnamespace);
        merge(&mut pubs, schema_publications(cat, nsp));
    }
    let except = relation_publications(cat, except_of, true);
    merge(
        &mut pubs,
        (cat.rows.publication.iter())
            .filter(|p| p.puballtables && !except.contains(&p.oid))
            .map(|p| p.oid)
            .collect(),
    );
    for pubid in pubs {
        let Some(p) = cat.publication_by_oid(pubid) else {
            continue;
        };
        d.update |= p.pubupdate;
        d.delete |= p.pubdelete;
        if !p.puballtables
            && (p.pubupdate || p.pubdelete)
            && rf_contains_invalid_column(cat, pubid, rel, &ancestors, p.pubviaroot)
        {
            if p.pubupdate {
                d.rf_ok.0 = false;
            }
            if p.pubdelete {
                d.rf_ok.1 = false;
            }
        }
        if p.pubupdate || p.pubdelete {
            let (c, g) = contains_invalid_column(cat, p, rel, &ancestors);
            if c || g {
                if p.pubupdate {
                    d.cols_ok.0 = !c;
                    d.gencols_ok.0 = !g;
                }
                if p.pubdelete {
                    d.cols_ok.1 = !c;
                    d.gencols_ok.1 = !g;
                }
            }
        }
    }
    d
}

/// `CheckCmdReplicaIdentity` (matches src/backend/executor/execReplication.c).
pub(crate) fn check_cmd_replica_identity(
    cat: &CatalogSnapshot,
    rel: &PgClass,
    cmd: CmdType,
) -> Result<()> {
    if rel.relkind == b'p' || !matches!(cmd, CmdType::Update | CmdType::Delete) {
        return Ok(());
    }
    if cat.rows.publication.is_empty() {
        return Ok(());
    }
    let d = build_pubdesc(cat, rel);
    let upd = cmd == CmdType::Update;
    let (rf, cols, gen_) = if upd {
        (d.rf_ok.0, d.cols_ok.0, d.gencols_ok.0)
    } else {
        (d.rf_ok.1, d.cols_ok.1, d.gencols_ok.1)
    };
    let name = rel.relname.as_str();
    let what = |det: &'static str| {
        let e = if upd {
            error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "cannot update table \"%s\"", name
            )
        } else {
            error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "cannot delete from table \"%s\"", name
            )
        };
        e.detail(det, vec![])
    };
    if !rf {
        return Err(what(
            "Column used in the publication WHERE expression is not part of the replica identity.",
        ));
    }
    if !cols {
        return Err(what(
            "Column list used by the publication does not cover the replica identity.",
        ));
    }
    if !gen_ {
        return Err(what(
            "Replica identity must not contain unpublished generated columns.",
        ));
    }
    if has_replica_index(cat, rel) || rel.relreplident == b'f' {
        return Ok(());
    }
    if upd && d.update {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot update table \"%s\" because it does not have a replica identity and publishes updates",
            name
        )
        .hint(
            "To enable updating the table, set REPLICA IDENTITY using ALTER TABLE.",
            vec![],
        ));
    }
    if !upd && d.delete {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot delete from table \"%s\" because it does not have a replica identity and publishes deletes",
            name
        )
        .hint(
            "To enable deleting from the table, set REPLICA IDENTITY using ALTER TABLE.",
            vec![],
        ));
    }
    Ok(())
}

// --- options ------------------------------------------------------------------------

struct PubOptions {
    publish_given: bool,
    actions: [bool; 4],
    via_root_given: bool,
    via_root: bool,
    gencols_given: bool,
    gencols: u8,
}

/// `SplitIdentifierString(.., ',')`: the identifiers (lowercased unless
/// quoted), or `None` for bad syntax.
fn split_identifier_string(s: &str) -> Option<Vec<String>> {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let skip = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    skip(&mut i);
    if i >= b.len() {
        return Some(out);
    }
    loop {
        let mut name = String::new();
        if i < b.len() && b[i] == '"' {
            i += 1;
            loop {
                if i >= b.len() {
                    return None;
                }
                if b[i] == '"' {
                    if i + 1 < b.len() && b[i + 1] == '"' {
                        name.push('"');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                name.push(b[i]);
                i += 1;
            }
        } else {
            while i < b.len() && b[i] != ',' && !b[i].is_ascii_whitespace() {
                name.push(b[i].to_ascii_lowercase());
                i += 1;
            }
            if name.is_empty() {
                return None;
            }
        }
        skip(&mut i);
        out.push(name);
        if i >= b.len() {
            return Some(out);
        }
        if b[i] != ',' {
            return None;
        }
        i += 1;
        skip(&mut i);
        if i >= b.len() {
            return None;
        }
    }
}

fn conflicting(cx: &Cx, d: &DefElem) -> PgError {
    cx.pos(
        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
        d.location,
    )
}

/// `parse_publication_options`.
fn parse_options(cx: &Cx, options: &[DefElem]) -> Result<PubOptions> {
    let mut o = PubOptions {
        publish_given: false,
        actions: [true; 4],
        via_root_given: false,
        via_root: false,
        gencols_given: false,
        gencols: GENCOLS_NONE,
    };
    for d in options {
        match d.defname.as_str() {
            "publish" => {
                if o.publish_given {
                    return Err(conflicting(cx, d));
                }
                o.actions = [false; 4];
                o.publish_given = true;
                let s = def_get_string(d)?;
                let Some(list) = split_identifier_string(&s) else {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "invalid list syntax in parameter \"%s\"", "publish"
                    ));
                };
                for item in list {
                    match item.as_str() {
                        "insert" => o.actions[0] = true,
                        "update" => o.actions[1] = true,
                        "delete" => o.actions[2] = true,
                        "truncate" => o.actions[3] = true,
                        _ => {
                            return Err(error!(
                                sqlstate::SYNTAX_ERROR,
                                "unrecognized value for publication option \"%s\": \"%s\"",
                                "publish",
                                item.as_str()
                            ));
                        }
                    }
                }
            }
            "publish_via_partition_root" => {
                if o.via_root_given {
                    return Err(conflicting(cx, d));
                }
                o.via_root_given = true;
                o.via_root = def_get_boolean(d)?;
            }
            "publish_generated_columns" => {
                if o.gencols_given {
                    return Err(conflicting(cx, d));
                }
                o.gencols_given = true;
                // defGetGeneratedColsOption
                let mut sval = String::new();
                if d.arg.is_some() {
                    sval = def_get_string(d)?;
                    if sval.eq_ignore_ascii_case("none") {
                        o.gencols = GENCOLS_NONE;
                        continue;
                    }
                    if sval.eq_ignore_ascii_case("stored") {
                        o.gencols = GENCOLS_STORED;
                        continue;
                    }
                }
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "invalid value for publication parameter \"%s\": \"%s\"",
                    d.defname.as_str(),
                    sval.as_str()
                )
                .detail(
                    "Valid values are \"%s\" and \"%s\".",
                    args!["none", "stored"],
                ));
            }
            n => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "unrecognized publication parameter: \"%s\"", n
                ));
            }
        }
    }
    Ok(o)
}

// --- object lists -------------------------------------------------------------------

/// A table of a publication (`PublicationRelInfo`).
struct PubRel {
    relid: Oid,
    raw_where: Option<Node>,
    /// The cooked row filter, as `nodeToString` text, and what it uses.
    qual: Option<(String, Vec<ObjAddr>)>,
    columns: Vec<String>,
    except: bool,
}

struct Objects {
    rels: Vec<PublicationTable>,
    except: Vec<PublicationTable>,
    schemas: Vec<Oid>,
}

/// `ObjectsInPublicationToOids`.
fn objects_in_publication(cx: &Cx, specs: &[ast::PublicationObjSpec]) -> Result<Objects> {
    let mut o = Objects {
        rels: Vec::new(),
        except: Vec::new(),
        schemas: Vec::new(),
    };
    for s in specs {
        match s.pubobjtype {
            PublicationObjSpecType::ExceptTable => {
                let mut t = s.pubtable.clone().unwrap();
                t.except = true;
                o.except.push(t);
            }
            PublicationObjSpecType::Table => {
                let mut t = s.pubtable.clone().unwrap();
                t.except = false;
                o.rels.push(t);
            }
            PublicationObjSpecType::TablesInSchema => {
                let n = s.name.as_deref().unwrap_or("");
                let Some(ns) = cx.cat.namespace_by_name(n) else {
                    return Err(error!(
                        sqlstate::UNDEFINED_SCHEMA,
                        "schema \"%s\" does not exist", n
                    ));
                };
                if !o.schemas.contains(&ns.oid) {
                    o.schemas.push(ns.oid);
                }
            }
            PublicationObjSpecType::TablesInCurSchema => {
                // fetch_search_path(false): without the implicit schemas
                let first = (cx.sp.path.iter())
                    .find(|&&n| n != catalog::PG_CATALOG_NAMESPACE && Some(n) != cx.sp.temp);
                let Some(&n) = first else {
                    return Err(error!(
                        sqlstate::UNDEFINED_SCHEMA,
                        "no schema has been selected for CURRENT_SCHEMA"
                    ));
                };
                if !o.schemas.contains(&n) {
                    o.schemas.push(n);
                }
            }
            PublicationObjSpecType::Continuation => unreachable!(),
        }
    }
    Ok(o)
}

/// `OpenTableList`.
fn open_table_list(cx: &Cx, tables: &[PublicationTable]) -> Result<Vec<PubRel>> {
    let cat = cx.cat;
    let mut relids: Vec<Oid> = Vec::new();
    let mut with_rf: Vec<Oid> = Vec::new();
    let mut with_cl: Vec<Oid> = Vec::new();
    let mut rels: Vec<PubRel> = Vec::new();
    for t in tables {
        let rv = &t.relation;
        let relid = cat
            .range_var_get_relid(
                cx.sp,
                rv.catalogname.as_deref(),
                rv.schemaname.as_deref(),
                &rv.relname,
                false,
            )?
            .unwrap();
        let rel = cat.rel(relid).unwrap();
        if relids.contains(&relid) {
            if t.where_clause.is_some() || with_rf.contains(&relid) {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "conflicting or redundant WHERE clauses for table \"%s\"",
                    rel.relname.as_str()
                ));
            }
            if !t.columns.is_empty() || with_cl.contains(&relid) {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "conflicting or redundant column lists for table \"%s\"",
                    rel.relname.as_str()
                ));
            }
            continue;
        }
        let mk = |relid: Oid| PubRel {
            relid,
            raw_where: t.where_clause.clone(),
            qual: None,
            columns: t.columns.clone(),
            except: t.except,
        };
        rels.push(mk(relid));
        relids.push(relid);
        if t.where_clause.is_some() {
            with_rf.push(relid);
        }
        if !t.columns.is_empty() {
            with_cl.push(relid);
        }
        if rv.inh && rel.relkind != b'p' {
            for child in cat.find_all_inheritors(relid) {
                if relids.contains(&child) {
                    if child != relid && (t.where_clause.is_some() || with_rf.contains(&child)) {
                        return Err(error!(
                            sqlstate::DUPLICATE_OBJECT,
                            "conflicting or redundant WHERE clauses for table \"%s\"",
                            rel.relname.as_str()
                        ));
                    }
                    if child != relid && (!t.columns.is_empty() || with_cl.contains(&child)) {
                        return Err(error!(
                            sqlstate::DUPLICATE_OBJECT,
                            "conflicting or redundant column lists for table \"%s\"",
                            rel.relname.as_str()
                        ));
                    }
                    continue;
                }
                rels.push(mk(child));
                relids.push(child);
                if t.where_clause.is_some() {
                    with_rf.push(child);
                }
                if !t.columns.is_empty() {
                    with_cl.push(child);
                }
            }
        }
    }
    Ok(rels)
}

fn relname(cat: &CatalogSnapshot, relid: Oid) -> String {
    cat.rel(relid).map_or(String::new(), |r| r.relname.clone())
}

/// `check_simple_rowfilter_expr_walker`.
fn check_simple_rowfilter(cx: &Cx, e: &Expr) -> Result<()> {
    let cat = cx.cat;
    let mut failure: Option<(&'static str, i32)> = None;
    walk_expr(e, 0, &mut |n, _| {
        if failure.is_some() {
            return false;
        }
        let user_op = |o: Oid| o >= FIRST_NORMAL_OBJECT_ID;
        let mut detail: Option<&'static str> = None;
        match n {
            Expr::Var(v) => {
                if v.varattno < 0 {
                    detail = Some("System columns are not allowed.");
                }
            }
            Expr::Op(o) => {
                if user_op(o.opno) {
                    detail = Some("User-defined operators are not allowed.");
                }
            }
            Expr::ScalarArrayOp(o) => {
                if user_op(o.opno) {
                    detail = Some("User-defined operators are not allowed.");
                }
            }
            Expr::RowCompare(r) => {
                if r.opnos.iter().any(|&o| user_op(o)) {
                    detail = Some("User-defined operators are not allowed.");
                }
            }
            Expr::Const(_)
            | Expr::Func(_)
            | Expr::Bool(_)
            | Expr::Relabel(_)
            | Expr::Collate(_)
            | Expr::Case(_)
            | Expr::CaseTest(_)
            | Expr::Array(_)
            | Expr::Row(_)
            | Expr::Coalesce(_)
            | Expr::MinMax(_)
            | Expr::XmlExpr(_)
            | Expr::NullTest(_)
            | Expr::BooleanTest(_) => {}
            _ => {
                detail = Some(
                    "Only columns, constants, built-in operators, built-in data types, built-in collations, and immutable built-in functions are allowed.",
                );
            }
        }
        if detail.is_none() {
            if n.typ() >= FIRST_NORMAL_OBJECT_ID {
                detail = Some("User-defined types are not allowed.");
            } else if node_has_mutable_or_user_function(cat, n) {
                detail = Some("User-defined or built-in mutable functions are not allowed.");
            } else if n.collation() >= FIRST_NORMAL_OBJECT_ID
                || input_collation(n) >= FIRST_NORMAL_OBJECT_ID
            {
                detail = Some("User-defined collations are not allowed.");
            }
        }
        if let Some(d) = detail {
            failure = Some((d, n.location()));
            return false;
        }
        true
    });
    match failure {
        Some((d, loc)) => Err(cx.pos(
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "invalid publication WHERE expression"
            )
            .detail(d, vec![]),
            loc,
        )),
        None => Ok(()),
    }
}

/// `exprInputCollation`.
fn input_collation(e: &Expr) -> Oid {
    match e {
        Expr::Func(f) => f.inputcollid,
        Expr::Op(o) => o.inputcollid,
        Expr::ScalarArrayOp(o) => o.inputcollid,
        _ => 0,
    }
}

/// `check_functions_in_node` with `contain_mutable_or_user_functions_checker`.
fn node_has_mutable_or_user_function(cat: &CatalogSnapshot, e: &Expr) -> bool {
    let bad =
        |f: Oid| f >= FIRST_NORMAL_OBJECT_ID || cat.proc(f).is_none_or(|p| p.provolatile != b'i');
    let opfunc = |op: Oid| cat.oper(op).map_or(0, |o| o.oprcode);
    match e {
        Expr::Func(f) => bad(f.funcid),
        Expr::Op(o) => bad(if o.opfuncid != 0 {
            o.opfuncid
        } else {
            opfunc(o.opno)
        }),
        Expr::ScalarArrayOp(o) => bad(if o.opfuncid != 0 {
            o.opfuncid
        } else {
            opfunc(o.opno)
        }),
        Expr::RowCompare(r) => r.opnos.iter().any(|&o| bad(opfunc(o))),
        Expr::CoerceViaIO(c) => {
            let out = cat.typ(c.arg.typ()).map_or(0, |t| t.typoutput);
            let inp = cat.typ(c.resulttype).map_or(0, |t| t.typinput);
            bad(out) || bad(inp)
        }
        _ => false,
    }
}

/// `TransformPubWhereClauses`.
fn transform_where_clauses(cx: &Cx, rels: &mut [PubRel], pubviaroot: bool) -> Result<()> {
    let cat = cx.cat;
    for r in rels {
        let Some(raw) = &r.raw_where else { continue };
        let rel = cat.rel(r.relid).unwrap();
        if !pubviaroot && rel.relkind == b'p' {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot use publication WHERE clause for relation \"%s\"",
                rel.relname.as_str()
            )
            .detail(
                "WHERE clause cannot be used for a partitioned table when %s is false.",
                args!["publish_via_partition_root"],
            ));
        }
        let mut ps = ParseState::new(cx);
        let ns = ps.add_relation(&crate::constraints::rangevar_of(cat, r.relid))?;
        ps.namespace.push(ns);
        let e = ps.with_kind(ExprKind::Where, |ps| ps.transform_expr(raw))?;
        let mut e = cx.coerce_to_boolean(e, "PUBLICATION WHERE")?;
        assign_expr_collations(cat, &mut e);
        crate::generated::expand_in_expr(cat, r.relid, &mut e);
        check_simple_rowfilter(cx, &e)?;
        let refs = crate::policycmds::stored_refs(cat, r.relid, &e)?;
        let text = crate::nodes::out::node_to_string_cat(cat, &e);
        r.qual = Some((text, refs));
    }
    Ok(())
}

/// `CheckPubRelationColumnList`.
fn check_column_lists(
    cat: &CatalogSnapshot,
    pubname: &str,
    rels: &[PubRel],
    publish_schema: bool,
    pubviaroot: bool,
) -> Result<()> {
    for r in rels {
        if r.columns.is_empty() {
            continue;
        }
        let rel = cat.rel(r.relid).unwrap();
        let nsp = cat
            .namespace(rel.relnamespace)
            .map_or("", |n| n.nspname.as_str());
        if publish_schema {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot use column list for relation \"%s.%s\" in publication \"%s\"",
                nsp,
                rel.relname.as_str(),
                pubname
            )
            .detail(
                "Column lists cannot be specified in publications containing FOR TABLES IN SCHEMA elements.",
                vec![],
            ));
        }
        if !pubviaroot && rel.relkind == b'p' {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot use column list for relation \"%s.%s\" in publication \"%s\"",
                nsp,
                rel.relname.as_str(),
                pubname
            )
            .detail(
                "Column lists cannot be specified for partitioned tables when %s is false.",
                args!["publish_via_partition_root"],
            ));
        }
    }
    Ok(())
}

/// `pub_collist_validate`: the attnums, sorted.
fn collist_validate(cat: &CatalogSnapshot, relid: Oid, columns: &[String]) -> Result<Vec<i16>> {
    let mut set: BTreeSet<i16> = BTreeSet::new();
    let relname = relname(cat, relid);
    for c in columns {
        // get_attnum also finds the system columns
        let attnum = cat
            .attribute_by_name(relid, c)
            .filter(|a| !a.attisdropped)
            .map(|a| a.attnum);
        let Some(attnum) = attnum else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist",
                c.as_str(),
                relname.as_str()
            ));
        };
        if attnum <= 0 {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "cannot use system column \"%s\" in publication column list",
                c.as_str()
            ));
        }
        if cat
            .columns(relid)
            .iter()
            .any(|a| a.attnum == attnum && a.attgenerated == b'v')
        {
            return Err(error!(
                sqlstate::INVALID_COLUMN_REFERENCE,
                "cannot use virtual generated column \"%s\" in publication column list",
                c.as_str()
            ));
        }
        if !set.insert(attnum) {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "duplicate column \"%s\" in publication column list",
                c.as_str()
            ));
        }
    }
    Ok(set.into_iter().collect())
}

/// `check_publication_add_relation`.
fn check_add_relation(cat: &CatalogSnapshot, r: &PubRel) -> Result<()> {
    let rel = cat.rel(r.relid).unwrap();
    let nsp = cat
        .namespace(rel.relnamespace)
        .map_or("", |n| n.nspname.as_str());
    // (the name parts are not quoted: the message encloses them)
    let name = if r.except {
        format!("{}.{}", nsp, rel.relname)
    } else {
        rel.relname.clone()
    };
    let fail = |detail: &'static str| {
        let e = if r.except {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot specify relation \"%s\" in the publication EXCEPT clause",
                name.as_str()
            )
        } else {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot add relation \"%s\" to publication",
                name.as_str()
            )
        };
        e.detail(detail, vec![])
    };
    if r.except && rel.relispartition {
        return Err(fail(
            "This operation is not supported for individual partitions.",
        ));
    }
    if !matches!(rel.relkind, b'r' | b'p') {
        return Err(fail(crate::tablecmds::relkind_detail(rel.relkind)));
    }
    if crate::tablecmds::is_system_class(cat, r.relid) || rel.relnamespace == 99 {
        return Err(fail("This operation is not supported for system tables."));
    }
    if rel.relpersistence == b't' {
        return Err(fail(
            "This operation is not supported for temporary tables.",
        ));
    }
    if rel.relpersistence == b'u' {
        return Err(fail("This operation is not supported for unlogged tables."));
    }
    Ok(())
}

/// `PublicationAddTables` (and `publication_add_relation`).
fn add_tables(
    ctx: &QueryCtx,
    mut cur: CatalogSnapshot,
    pubid: Oid,
    rels: &[PubRel],
    if_not_exists: bool,
) -> Result<CatalogSnapshot> {
    for r in rels {
        let rel = cur.rel(r.relid).unwrap().clone();
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(crate::aclchk::not_owner_error(
                crate::aclchk::relkind_objtype(rel.relkind),
                &rel.relname,
            ));
        }
        let p = cur.publication_by_oid(pubid).unwrap().clone();
        if cur.publication_rel(r.relid, pubid).is_some() {
            if if_not_exists {
                continue;
            }
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "relation \"%s\" is already member of publication \"%s\"",
                rel.relname.as_str(),
                p.pubname.as_str()
            ));
        }
        check_add_relation(&cur, r)?;
        let attrs = collist_validate(&cur, r.relid, &r.columns)?;
        let (qual, refs) = match &r.qual {
            Some((t, refs)) => (Some(t.as_str()), refs.as_slice()),
            None => (None, &[][..]),
        };
        cur = cur
            .pubrel_insert(ctx.xact, pubid, r.relid, r.except, qual, &attrs, refs)?
            .1;
        ctx.xact.command_counter_increment()?;
    }
    Ok(cur)
}

/// `check_publication_add_schema`.
fn check_add_schema(cat: &CatalogSnapshot, schemaid: Oid) -> Result<()> {
    let n = cat.namespace(schemaid).map_or("", |n| n.nspname.as_str());
    if schemaid == catalog::PG_CATALOG_NAMESPACE || schemaid == 99 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot add schema \"%s\" to publication", n
        )
        .detail(
            "This operation is not supported for system schemas.",
            vec![],
        ));
    }
    if n.starts_with("pg_temp_") || n.starts_with("pg_toast_temp_") {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot add schema \"%s\" to publication", n
        )
        .detail("Temporary schemas cannot be replicated.", vec![]));
    }
    Ok(())
}

/// `PublicationAddSchemas` (and `publication_add_schema`).
fn add_schemas(
    ctx: &QueryCtx,
    mut cur: CatalogSnapshot,
    pubid: Oid,
    schemas: &[Oid],
    if_not_exists: bool,
) -> Result<CatalogSnapshot> {
    for &s in schemas {
        if cur.publication_namespace(s, pubid).is_some() {
            if if_not_exists {
                continue;
            }
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "schema \"%s\" is already member of publication \"%s\"",
                cur.namespace(s).map_or("", |n| n.nspname.as_str()),
                cur.publication_by_oid(pubid).unwrap().pubname.as_str()
            ));
        }
        check_add_schema(&cur, s)?;
        cur = cur.pubnsp_insert(ctx.xact, pubid, s)?.1;
        ctx.xact.command_counter_increment()?;
    }
    Ok(cur)
}

fn check_database_create(ctx: &QueryCtx, role: Oid, superuser: bool) -> Result<()> {
    let cat = ctx.catalog;
    if superuser
        || cat.object_aclcheck(
            catalog::PG_DATABASE_RELID,
            cat.db.oid,
            role,
            catalog::ACL_CREATE,
        )
    {
        return Ok(());
    }
    let name = cat.database(cat.db.oid).map_or("", |d| d.datname.as_str());
    Err(crate::aclchk::aclcheck_error(ObjectType::Database, name))
}

// --- CREATE PUBLICATION ---------------------------------------------------------------

fn create_publication(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreatePublicationStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    check_database_create(ctx, ctx.role, ctx.superuser)?;
    if !ctx.superuser && (s.for_all_tables || s.for_all_sequences) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to create a FOR ALL TABLES or ALL SEQUENCES publication"
        ));
    }
    if cat.publication_by_name(&s.pubname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "publication \"%s\" already exists",
            s.pubname.as_str()
        ));
    }
    let o = parse_options(cx, &s.options)?;
    if s.for_all_sequences && (o.publish_given || o.via_root_given || o.gencols_given) {
        notices.push(
            PgError::new(
                errors::Severity::Notice,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "publication parameters are not applicable to sequence synchronization and will be ignored for sequences",
                vec![],
            ),
        );
    }
    let flags = PubFlags {
        all_tables: s.for_all_tables,
        all_sequences: s.for_all_sequences,
        insert: o.actions[0],
        update: o.actions[1],
        delete: o.actions[2],
        truncate: o.actions[3],
        via_root: o.via_root,
        gencols: o.gencols,
    };
    let (pubid, mut cur) = cat.pub_insert(ctx.xact, &s.pubname, ctx.role, flags)?;
    ctx.xact.command_counter_increment()?;
    let objs = objects_in_publication(cx, &s.pubobjects)?;
    let cx2 = cx.with_cat(&cur);
    if s.for_all_tables {
        if !objs.except.is_empty() {
            let rels = open_table_list(&cx2, &objs.except)?;
            cur = add_tables(ctx, cur, pubid, &rels, true)?;
        }
    } else if !s.for_all_sequences {
        if !objs.schemas.is_empty() && !ctx.superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be superuser to create FOR TABLES IN SCHEMA publication"
            ));
        }
        if !objs.rels.is_empty() {
            let mut rels = open_table_list(&cx2, &objs.rels)?;
            transform_where_clauses(&cx2, &mut rels, o.via_root)?;
            check_column_lists(
                &cur,
                &s.pubname,
                &rels,
                !objs.schemas.is_empty(),
                o.via_root,
            )?;
            cur = add_tables(ctx, cur, pubid, &rels, true)?;
        }
        if !objs.schemas.is_empty() {
            cur = add_schemas(ctx, cur, pubid, &objs.schemas, true)?;
        }
    }
    // with wal_level replica or more, a logical slot enables decoding
    if ctx.guc.guc().enum_str("wal_level") == "minimal" {
        notices.push(
            PgError::new(
                errors::Severity::Warning,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "logical decoding must be enabled to publish logical changes",
                vec![],
            )
            .hint(
                "Before creating subscriptions, ensure that \"wal_level\" is set to \"replica\" or higher.",
                vec![],
            ),
        );
    }
    Ok(cur)
}

// --- ALTER PUBLICATION ------------------------------------------------------------------

/// `AlterPublicationOptions`.
fn alter_options(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterPublicationStmt,
    p: &PgPublication,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let o = parse_options(cx, &s.options)?;
    if p.puballsequences && (o.publish_given || o.via_root_given || o.gencols_given) {
        notices.push(PgError::new(
            errors::Severity::Notice,
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "publication parameters are not applicable to sequence synchronization and will be ignored for sequences",
            vec![],
        ));
    }
    if !p.puballtables && o.via_root_given && !o.via_root {
        for relid in included_relations(cat, p.oid, PartOpt::Root) {
            let Some(r) = cat.publication_rel(relid, p.oid) else {
                continue;
            };
            let has_rf = r.prqual.is_some();
            let has_cl = r.prattrs.is_some();
            if !has_rf && !has_cl {
                continue;
            }
            let Some(rel) = cat.rel(relid) else { continue };
            if rel.relkind != b'p' {
                continue;
            }
            let e = error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot set parameter \"%s\" to false for publication \"%s\"",
                "publish_via_partition_root",
                s.pubname.as_str()
            );
            let a = args![rel.relname.as_str(), "publish_via_partition_root"];
            return Err(if has_rf {
                e.detail("The publication contains a WHERE clause for partitioned table \"%s\", which is not allowed when \"%s\" is false.", a)
            } else {
                e.detail("The publication contains a column list for partitioned table \"%s\", which is not allowed when \"%s\" is false.", a)
            });
        }
    }
    cat.pub_update(
        ctx.xact,
        p.oid,
        o.publish_given.then_some(o.actions),
        o.via_root_given.then_some(o.via_root),
        o.gencols_given.then_some(o.gencols),
        None,
    )
}

/// `PublicationDropTables`.
fn drop_tables(
    cx: &Cx,
    ctx: &QueryCtx,
    cur: CatalogSnapshot,
    pubid: Oid,
    rels: &[PubRel],
    missing_ok: bool,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let mut cur = cur;
    for r in rels {
        if !r.columns.is_empty() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "column list must not be specified in ALTER PUBLICATION ... DROP"
            ));
        }
        let Some(pr) = cur.publication_rel(r.relid, pubid).map(|p| p.oid) else {
            if missing_ok {
                continue;
            }
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "relation \"%s\" is not part of the publication",
                relname(&cur, r.relid)
            ));
        };
        if r.raw_where.is_some() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "cannot use a WHERE clause when removing a table from a publication"
            ));
        }
        let cx2 = cx.with_cat(&cur);
        cur = crate::typecmds::perform_deletion(
            &cx2,
            ctx,
            &[(PG_PUBLICATION_REL, pr, 0)],
            true,
            notices,
        )?;
        ctx.xact.command_counter_increment()?;
    }
    Ok(cur)
}

/// `PublicationDropSchemas`.
fn drop_schemas(
    cx: &Cx,
    ctx: &QueryCtx,
    cur: CatalogSnapshot,
    pubid: Oid,
    schemas: &[Oid],
    missing_ok: bool,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let mut cur = cur;
    for &sid in schemas {
        let Some(ps) = cur.publication_namespace(sid, pubid).map(|p| p.oid) else {
            if missing_ok {
                continue;
            }
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "tables from schema \"%s\" are not part of the publication",
                cur.namespace(sid).map_or("", |n| n.nspname.as_str())
            ));
        };
        let cx2 = cx.with_cat(&cur);
        cur = crate::typecmds::perform_deletion(
            &cx2,
            ctx,
            &[(PG_PUBLICATION_NAMESPACE, ps, 0)],
            true,
            notices,
        )?;
        ctx.xact.command_counter_increment()?;
    }
    Ok(cur)
}

/// `CheckAlterPublication`.
fn check_alter(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    s: &ast::AlterPublicationStmt,
    p: &PgPublication,
    have_tables: bool,
    have_schemas: bool,
) -> Result<()> {
    use ast::AlterPublicationAction as A;
    if matches!(s.action, A::AddObjects | A::SetObjects) && have_schemas && !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to add or set schemas"
        ));
    }
    if s.for_all_tables && !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to set ALL TABLES"
        ));
    }
    if s.for_all_sequences && !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to set ALL SEQUENCES"
        ));
    }
    let name = p.pubname.as_str();
    let state = sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE;
    let all_msg = |schemas: bool| -> PgError {
        match (p.puballtables, p.puballsequences, schemas) {
            (true, true, true) => error!(state, "publication \"%s\" is defined as FOR ALL TABLES, ALL SEQUENCES", name)
                .detail("Schemas cannot be added to or dropped from FOR ALL TABLES, ALL SEQUENCES publications.", vec![]),
            (true, true, false) => error!(state, "publication \"%s\" is defined as FOR ALL TABLES, ALL SEQUENCES", name)
                .detail("Tables or sequences cannot be added to or dropped from FOR ALL TABLES, ALL SEQUENCES publications.", vec![]),
            (true, false, true) => error!(state, "publication \"%s\" is defined as FOR ALL TABLES", name)
                .detail("Schemas cannot be added to or dropped from FOR ALL TABLES publications.", vec![]),
            (true, false, false) => error!(state, "publication \"%s\" is defined as FOR ALL TABLES", name)
                .detail("Tables or sequences cannot be added to or dropped from FOR ALL TABLES publications.", vec![]),
            (false, _, true) => error!(state, "publication \"%s\" is defined as FOR ALL SEQUENCES", name)
                .detail("Schemas cannot be added to or dropped from FOR ALL SEQUENCES publications.", vec![]),
            (false, _, false) => error!(state, "publication \"%s\" is defined as FOR ALL SEQUENCES", name)
                .detail("Tables or sequences cannot be added to or dropped from FOR ALL SEQUENCES publications.", vec![]),
        }
    };
    if have_schemas && (p.puballtables || p.puballsequences) {
        return Err(all_msg(true));
    }
    if have_tables && (p.puballtables || p.puballsequences) {
        return Err(all_msg(false));
    }
    if (s.for_all_tables || s.for_all_sequences)
        && (is_table_publication(cat, p.oid) || is_schema_publication(cat, p.oid))
    {
        let e = if s.for_all_tables {
            error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "publication \"%s\" does not support ALL TABLES operations", name
            )
        } else {
            error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "publication \"%s\" does not support ALL SEQUENCES operations", name
            )
        };
        return Err(e.detail(
            "This operation requires the publication to be defined as FOR ALL TABLES/SEQUENCES or to be empty.",
            vec![],
        ));
    }
    Ok(())
}

fn alter_publication(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterPublicationStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    use ast::AlterPublicationAction as A;
    let cat = cx.cat;
    let Some(p) = cat.publication_by_name(&s.pubname) else {
        return Err(pub_missing(&s.pubname));
    };
    if !crate::aclchk::owns(ctx, p.pubowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Publication,
            &s.pubname,
        ));
    }
    let p = p.clone();
    let objs = if s.options.is_empty() {
        objects_in_publication(cx, &s.pubobjects)?
    } else {
        Objects {
            rels: Vec::new(),
            except: Vec::new(),
            schemas: Vec::new(),
        }
    };
    if !s.options.is_empty() {
        return alter_options(cx, ctx, s, &p, notices);
    }
    let have_tables = !objs.rels.is_empty();
    let have_schemas = !objs.schemas.is_empty();
    check_alter(cat, ctx, s, &p, have_tables, have_schemas)?;
    let tables: Vec<PublicationTable> = objs.rels.iter().chain(&objs.except).cloned().collect();
    let mut cur = CatalogSnapshot::new(cat.db, cat.rows.clone());
    let pubid = p.oid;

    // AlterPublicationTables
    if !(tables.is_empty() && s.action != A::SetObjects) {
        let mut rels = open_table_list(cx, &tables)?;
        match s.action {
            A::AddObjects => {
                transform_where_clauses(cx, &mut rels, p.pubviaroot)?;
                let publish_schema = have_schemas || is_schema_publication(cat, pubid);
                check_column_lists(cat, &p.pubname, &rels, publish_schema, p.pubviaroot)?;
                cur = add_tables(ctx, cur, pubid, &rels, false)?;
            }
            A::DropObjects => {
                cur = drop_tables(cx, ctx, cur, pubid, &rels, false, notices)?;
            }
            A::SetObjects => {
                let oldrelids: Vec<Oid> = if s.for_all_tables || s.for_all_sequences {
                    if p.puballtables {
                        excluded_relations(cat, pubid, PartOpt::Root)
                    } else {
                        Vec::new()
                    }
                } else {
                    let v = included_relations(cat, pubid, PartOpt::Root);
                    transform_where_clauses(cx, &mut rels, p.pubviaroot)?;
                    check_column_lists(cat, &p.pubname, &rels, have_schemas, p.pubviaroot)?;
                    v
                };
                let mut delrels: Vec<PubRel> = Vec::new();
                for old in oldrelids {
                    let (oldwhere, oldcols) = match cat.publication_rel(old, pubid) {
                        Some(r) => (
                            r.prqual.as_ref().map(|q| q.to_string()),
                            r.prattrs
                                .clone()
                                .map(|a| a.into_iter().collect::<BTreeSet<i16>>()),
                        ),
                        None => (None, None),
                    };
                    let mut found = false;
                    for n in &rels {
                        let newcols = collist_validate(cat, n.relid, &n.columns)?;
                        let newcols = (!n.columns.is_empty())
                            .then(|| newcols.into_iter().collect::<BTreeSet<i16>>());
                        if n.relid == old {
                            let newwhere = n.qual.as_ref().map(|q| q.0.clone());
                            if oldwhere == newwhere && oldcols == newcols {
                                found = true;
                                break;
                            }
                        }
                    }
                    if !found {
                        delrels.push(PubRel {
                            relid: old,
                            raw_where: None,
                            qual: None,
                            columns: Vec::new(),
                            except: false,
                        });
                    }
                }
                cur = drop_tables(cx, ctx, cur, pubid, &delrels, true, notices)?;
                cur = add_tables(ctx, cur, pubid, &rels, true)?;
            }
        }
    }

    // AlterPublicationSchemas
    if !(objs.schemas.is_empty() && s.action != A::SetObjects) {
        match s.action {
            A::AddObjects => {
                for relid in included_relations(cat, pubid, PartOpt::Root) {
                    if cat
                        .publication_rel(relid, pubid)
                        .is_some_and(|r| r.prattrs.is_some())
                    {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "cannot add schema to publication \"%s\"",
                            s.pubname.as_str()
                        )
                        .detail(
                            "Schemas cannot be added if any tables that specify a column list are already part of the publication.",
                            vec![],
                        ));
                    }
                }
                cur = add_schemas(ctx, cur, pubid, &objs.schemas, false)?;
            }
            A::DropObjects => {
                cur = drop_schemas(cx, ctx, cur, pubid, &objs.schemas, false, notices)?;
            }
            A::SetObjects => {
                let old = publication_schemas(cat, pubid);
                let del: Vec<Oid> = old
                    .into_iter()
                    .filter(|o| !objs.schemas.contains(o))
                    .collect();
                cur = drop_schemas(cx, ctx, cur, pubid, &del, true, notices)?;
                cur = add_schemas(ctx, cur, pubid, &objs.schemas, true)?;
            }
        }
    }

    // AlterPublicationAllFlags
    if s.for_all_tables || s.for_all_sequences {
        let p2 = cur.publication_by_oid(pubid).unwrap();
        if s.for_all_tables != p2.puballtables || s.for_all_sequences != p2.puballsequences {
            cur = cur.pub_update(
                ctx.xact,
                pubid,
                None,
                None,
                None,
                Some((s.for_all_tables, s.for_all_sequences)),
            )?;
        }
    }
    Ok(cur)
}

// --- DROP, RENAME, OWNER ----------------------------------------------------------------

fn drop_publications(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut roots: Vec<ObjAddr> = Vec::new();
    for o in &d.objects {
        let Node::String(name) = o else {
            return Err(crate::analyze::not_supported("this DROP target"));
        };
        let Some(p) = cat.publication_by_name(name) else {
            if !d.missing_ok {
                return Err(pub_missing(name));
            }
            notices.push(notice(
                "publication \"%s\" does not exist, skipping",
                args![name.as_str()],
            ));
            continue;
        };
        if !crate::aclchk::owns(ctx, p.pubowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Publication,
                name,
            ));
        }
        let a = (PG_PUBLICATION, p.oid, 0);
        if !roots.contains(&a) {
            roots.push(a);
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        d.behavior == DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

fn node_name(n: &Option<Node>) -> &str {
    match n {
        Some(Node::String(s)) => s,
        _ => "",
    }
}

fn rename(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let name = node_name(&r.object);
    let Some(p) = cat.publication_by_name(name) else {
        return Err(pub_missing(name));
    };
    if !ctx.superuser && !cat.has_privs_of_role(ctx.role, p.pubowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Publication,
            name,
        ));
    }
    if cat.publication_by_name(&r.newname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "publication \"%s\" already exists",
            r.newname.as_str()
        ));
    }
    cat.pub_rename(ctx.xact, p.oid, &r.newname)
}

/// `AlterPublicationOwner_internal`.
fn alter_owner(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterOwnerStmt,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let name = node_name(&a.object);
    let new_owner = crate::tablecmds::role_oid(cat, ctx, &a.newowner)?;
    let Some(p) = cat.publication_by_name(name) else {
        return Err(pub_missing(name));
    };
    if p.pubowner == new_owner {
        return Ok(None);
    }
    if !ctx.superuser {
        if !crate::aclchk::owns(ctx, p.pubowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Publication,
                name,
            ));
        }
        crate::foreigncmds::check_can_set_role(ctx, new_owner)?;
        check_database_create(ctx, new_owner, cat.is_superuser(new_owner))?;
        if !cat.is_superuser(new_owner)
            && (p.puballtables || p.puballsequences || is_schema_publication(cat, p.oid))
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to change owner of publication \"%s\"",
                name
            )
            .hint(
                "The owner of a FOR ALL TABLES or ALL SEQUENCES or TABLES IN SCHEMA publication must be a superuser.",
                vec![],
            ));
        }
    }
    Ok(Some(cat.pubsub_set_owner(
        ctx.xact,
        PG_PUBLICATION,
        p.oid,
        new_owner,
    )?))
}

// --- descriptions ----------------------------------------------------------------------

/// `getObjectDescription` of the publication classes.
pub(crate) fn describe(cx: &Cx, class: Oid, obj: Oid) -> Msg {
    let cat = cx.cat;
    let pubname = |id: Oid| {
        cat.publication_by_oid(id)
            .map_or(String::new(), |p| p.pubname.clone())
    };
    match class {
        PG_PUBLICATION => Msg {
            id: "publication %s",
            args: args![pubname(obj)],
        },
        PG_PUBLICATION_NAMESPACE => {
            let p = cat.publication_namespace_by_oid(obj);
            Msg {
                id: "publication of schema %s in publication %s",
                args: args![
                    p.and_then(|p| cat.namespace(p.pnnspid))
                        .map_or("", |n| n.nspname.as_str()),
                    pubname(p.map_or(0, |p| p.pnpubid))
                ],
            }
        }
        _ => {
            let r = cat.publication_rel_by_oid(obj);
            Msg {
                id: if r.is_some_and(|r| r.prexcept) {
                    "exclusion of %s from publication %s"
                } else {
                    "publication of %s in publication %s"
                },
                args: vec![
                    Arg::Msg(crate::typecmds::describe(
                        cx,
                        (1259, r.map_or(0, |r| r.prrelid), 0),
                    )),
                    Arg::from(pubname(r.map_or(0, |r| r.prpubid))),
                ],
            }
        }
    }
}

/// ATExecAttachPartition: the table can't be in a publication's EXCEPT clause.
pub(crate) fn check_attach_partition(cat: &CatalogSnapshot, relid: Oid) -> Result<()> {
    let names: Vec<String> = relation_publications(cat, relid, true)
        .into_iter()
        .filter_map(|p| cat.publication_by_oid(p))
        .map(|p| format!("\"{}\"", p.pubname))
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    let rel = relname(cat, relid);
    let list = names.join(", ");
    let e = if names.len() == 1 {
        error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot attach table \"%s\" as partition because it is referenced in publication %s EXCEPT clause",
            rel.as_str(),
            list.as_str()
        )
    } else {
        error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot attach table \"%s\" as partition because it is referenced in publications %s EXCEPT clause",
            rel.as_str(),
            list.as_str()
        )
    };
    Err(e
        .detail(
            "The publication EXCEPT clause cannot contain tables that are partitions.",
            vec![],
        )
        .hint(
            "Change the publication's EXCEPT clause using ALTER PUBLICATION ... SET ALL TABLES.",
            vec![],
        ))
}

/// A publication WHERE clause using column `attnum` of `relid`: the
/// description of its `pg_publication_rel` entry (ATExecAlterColumnType).
pub(crate) fn where_clause_user(cat: &CatalogSnapshot, relid: Oid, attnum: i16) -> Option<Msg> {
    for r in &cat.rows.publication_rel {
        if r.prrelid != relid {
            continue;
        }
        let Some(q) = &r.prqual else { continue };
        let Ok(e) = crate::nodes::read::string_to_node(q) else {
            continue;
        };
        let mut uses = false;
        walk_expr(&e, 0, &mut |n, _| {
            if let Expr::Var(v) = n {
                uses |= v.varattno == attnum;
            }
            true
        });
        if uses {
            return Some(Msg {
                id: "publication of %s in publication %s",
                args: vec![
                    Arg::from(format!("table {}", relname(cat, relid))),
                    Arg::from(
                        cat.publication_by_oid(r.prpubid)
                            .map_or("", |p| p.pubname.as_str()),
                    ),
                ],
            });
        }
    }
    None
}
