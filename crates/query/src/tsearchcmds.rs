//! CREATE/ALTER/DROP TEXT SEARCH DICTIONARY, CONFIGURATION, TEMPLATE and
//! PARSER (matches src/backend/commands/tsearchcmds.c). RENAME, OWNER TO and
//! SET SCHEMA of these objects go through `opcmds` (alter.c); COMMENT goes
//! through `comment`. The rows are written by `catalog::tsearch`.
//!
//! Only the built-in default parser's token types are known (`getTokenTypes`
//! on another parser is not supported).

use crate::QueryCtx;
use crate::analyze::{Cx, not_supported};
use crate::opcmds::{
    check_schema_create, creation_namespace, lookup_func_name, name_list, names_of, names_ref,
    rettype, schema_missing, skip,
};
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, PG_TS_CONFIG, PG_TS_DICT, PG_TS_PARSER, PG_TS_TEMPLATE};
use errors::{Arg, Msg, PgError, Result, args, error, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use storage::Oid;
use types::tsearch::dict::{self, DefArg, DictEnv, Dictionary};
use types::tsearch::wparser::TOK_ALIAS;

const INT4: Oid = 23;
const VOID: Oid = 2278;
const INTERNAL: Oid = 2281;
const TSQUERY: Oid = 3615;
const DEFAULT_PARSER: Oid = types::tsearch::config::DEFAULT_PARSER_OID;

pub fn is_ts_type(t: ObjectType) -> bool {
    class_of(t).is_some()
}

/// The catalog class of a text search object type.
pub fn class_of(t: ObjectType) -> Option<Oid> {
    Some(match t {
        ObjectType::TsDictionary => PG_TS_DICT,
        ObjectType::TsConfiguration => PG_TS_CONFIG,
        ObjectType::TsTemplate => PG_TS_TEMPLATE,
        ObjectType::TsParser => PG_TS_PARSER,
        _ => return None,
    })
}

pub fn is_ts_class(c: Oid) -> bool {
    matches!(c, PG_TS_DICT | PG_TS_CONFIG | PG_TS_TEMPLATE | PG_TS_PARSER)
}

fn kind_name(class: Oid) -> &'static str {
    match class {
        PG_TS_DICT => "dictionary",
        PG_TS_CONFIG => "configuration",
        PG_TS_TEMPLATE => "template",
        _ => "parser",
    }
}

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Define(d) => is_ts_type(d.kind),
        Stmt::AlterTSDictionary(_) | Stmt::AlterTSConfiguration(_) => true,
        Stmt::Drop(d) => is_ts_type(d.remove_type),
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    let pick = |t: ObjectType, v: [&'static str; 4]| match t {
        ObjectType::TsDictionary => v[0],
        ObjectType::TsConfiguration => v[1],
        ObjectType::TsTemplate => v[2],
        _ => v[3],
    };
    match stmt {
        Stmt::Define(d) => pick(
            d.kind,
            [
                "CREATE TEXT SEARCH DICTIONARY",
                "CREATE TEXT SEARCH CONFIGURATION",
                "CREATE TEXT SEARCH TEMPLATE",
                "CREATE TEXT SEARCH PARSER",
            ],
        ),
        Stmt::AlterTSDictionary(_) => "ALTER TEXT SEARCH DICTIONARY",
        Stmt::AlterTSConfiguration(_) => "ALTER TEXT SEARCH CONFIGURATION",
        Stmt::Drop(d) => pick(
            d.remove_type,
            [
                "DROP TEXT SEARCH DICTIONARY",
                "DROP TEXT SEARCH CONFIGURATION",
                "DROP TEXT SEARCH TEMPLATE",
                "DROP TEXT SEARCH PARSER",
            ],
        ),
        _ => "???",
    }
}

/// The ALTER command tag for RENAME / OWNER / SET SCHEMA.
pub fn alter_tag(t: ObjectType) -> &'static str {
    match t {
        ObjectType::TsDictionary => "ALTER TEXT SEARCH DICTIONARY",
        ObjectType::TsConfiguration => "ALTER TEXT SEARCH CONFIGURATION",
        ObjectType::TsTemplate => "ALTER TEXT SEARCH TEMPLATE",
        _ => "ALTER TEXT SEARCH PARSER",
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
        ));
    }
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::Define(d) => Some(match d.kind {
            ObjectType::TsDictionary => define_dictionary(&cx, ctx, d)?,
            ObjectType::TsConfiguration => define_configuration(&cx, ctx, d)?,
            ObjectType::TsTemplate => define_template(&cx, ctx, d)?,
            _ => define_parser(&cx, ctx, d)?,
        }),
        Stmt::AlterTSDictionary(a) => Some(alter_dictionary(&cx, ctx, a)?),
        Stmt::AlterTSConfiguration(a) => Some(alter_configuration(&cx, ctx, a, &mut notices)?),
        Stmt::Drop(d) => drop_objects(&cx, ctx, d, &mut notices)?,
        _ => unreachable!(),
    };
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

// --- lookups ---------------------------------------------------------------

fn find(cat: &CatalogSnapshot, cx: &Cx, class: Oid, names: &[String]) -> Result<Option<Oid>> {
    let n = names_ref(names);
    match class {
        PG_TS_DICT => cat.ts_dict_oid_by_names(cx.sp, &n),
        PG_TS_CONFIG => cat.ts_config_oid_by_names(cx.sp, &n),
        PG_TS_TEMPLATE => cat.ts_template_oid_by_names(cx.sp, &n),
        _ => cat.ts_parser_oid_by_names(cx.sp, &n),
    }
}

/// `get_ts_*_oid`.
pub fn lookup(cx: &Cx, class: Oid, names: &[String], missing_ok: bool) -> Result<Option<Oid>> {
    if let Some(o) = find(cx.cat, cx, class, names)? {
        return Ok(Some(o));
    }
    if missing_ok {
        return Ok(None);
    }
    if let Some(s) = schema_missing(cx, names) {
        return Err(error!(
            sqlstate::UNDEFINED_SCHEMA,
            "schema \"%s\" does not exist", s
        ));
    }
    let l = name_list(names);
    Err(match class {
        PG_TS_DICT => error!(
            sqlstate::UNDEFINED_OBJECT,
            "text search dictionary \"%s\" does not exist", l
        ),
        PG_TS_CONFIG => error!(
            sqlstate::UNDEFINED_OBJECT,
            "text search configuration \"%s\" does not exist", l
        ),
        PG_TS_TEMPLATE => error!(
            sqlstate::UNDEFINED_OBJECT,
            "text search template \"%s\" does not exist", l
        ),
        _ => error!(
            sqlstate::UNDEFINED_OBJECT,
            "text search parser \"%s\" does not exist", l
        ),
    })
}

/// Name, namespace and owner (0: none) of an object.
pub fn row_info(cat: &CatalogSnapshot, class: Oid, id: Oid) -> (String, Oid, Oid) {
    match class {
        PG_TS_DICT => cat
            .ts_dict_by_oid(id)
            .map(|d| (d.dictname.clone(), d.dictnamespace, d.dictowner)),
        PG_TS_CONFIG => cat
            .ts_config_by_oid(id)
            .map(|d| (d.cfgname.clone(), d.cfgnamespace, d.cfgowner)),
        PG_TS_TEMPLATE => cat.ts_template_name(id).map(|(n, s)| (s.to_string(), n, 0)),
        _ => cat.ts_parser_name(id).map(|(n, s)| (s.to_string(), n, 0)),
    }
    .unwrap_or_default()
}

/// The columns (name, namespace, owner) ALTER sets.
pub fn columns(class: Oid) -> (&'static str, &'static str, &'static str) {
    match class {
        PG_TS_DICT => ("dictname", "dictnamespace", "dictowner"),
        PG_TS_CONFIG => ("cfgname", "cfgnamespace", "cfgowner"),
        PG_TS_TEMPLATE => ("tmplname", "tmplnamespace", ""),
        _ => ("prsname", "prsnamespace", ""),
    }
}

/// `IsThereXInNamespace`: the object `name` exists in `ns`.
pub fn exists_in(cat: &CatalogSnapshot, class: Oid, name: &str, ns: Oid) -> bool {
    let r = &cat.rows;
    match class {
        PG_TS_DICT => r
            .ts_dict
            .iter()
            .any(|d| d.dictname == name && d.dictnamespace == ns),
        PG_TS_CONFIG => r
            .ts_config
            .iter()
            .any(|d| d.cfgname == name && d.cfgnamespace == ns),
        PG_TS_TEMPLATE => r
            .ts_template
            .iter()
            .any(|d| d.tmplname == name && d.tmplnamespace == ns),
        _ => r
            .ts_parser
            .iter()
            .any(|d| d.prsname == name && d.prsnamespace == ns),
    }
}

/// `report_namespace_conflict`.
pub fn namespace_conflict(cat: &CatalogSnapshot, class: Oid, name: &str, ns: Oid) -> PgError {
    let n = cat
        .namespace(ns)
        .map_or(String::new(), |n| n.nspname.clone());
    match class {
        PG_TS_DICT => error!(
            sqlstate::DUPLICATE_OBJECT,
            "text search dictionary \"%s\" already exists in schema \"%s\"", name, n
        ),
        PG_TS_CONFIG => error!(
            sqlstate::DUPLICATE_OBJECT,
            "text search configuration \"%s\" already exists in schema \"%s\"", name, n
        ),
        PG_TS_TEMPLATE => error!(
            sqlstate::DUPLICATE_OBJECT,
            "text search template \"%s\" already exists in schema \"%s\"", name, n
        ),
        _ => error!(
            sqlstate::DUPLICATE_OBJECT,
            "text search parser \"%s\" already exists in schema \"%s\"", name, n
        ),
    }
}

/// `check_object_ownership` for a text search object (parsers and
/// templates are owned by superusers).
fn check_owner(ctx: &QueryCtx, class: Oid, owner: Oid, names: &[String]) -> Result<()> {
    match class {
        PG_TS_DICT | PG_TS_CONFIG => {
            if crate::aclchk::owns(ctx, owner) {
                Ok(())
            } else {
                let t = if class == PG_TS_DICT {
                    ObjectType::TsDictionary
                } else {
                    ObjectType::TsConfiguration
                };
                Err(crate::aclchk::not_owner_error(t, &name_list(names)))
            }
        }
        _ if ctx.superuser => Ok(()),
        _ => Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser"
        )),
    }
}

/// COMMENT ON target: `(class, oid)` after the ownership check.
pub fn comment_target(
    cx: &Cx,
    ctx: &QueryCtx,
    t: ObjectType,
    names: &[String],
) -> Result<(Oid, Oid)> {
    let class = class_of(t).unwrap();
    let id = lookup(cx, class, names, false)?.unwrap();
    let (_, _, owner) = row_info(cx.cat, class, id);
    check_owner(ctx, class, owner, names)?;
    Ok((class, id))
}

// --- options ---------------------------------------------------------------

/// `defGetString`-style conversion of a parsed option.
fn to_dict_elem(d: &ast::DefElem) -> Result<dict::DefElem> {
    let arg = match &d.arg {
        None => None,
        Some(Node::Integer(i)) => Some(DefArg::Int(*i)),
        Some(Node::Float(s)) => Some(DefArg::Float(s.clone())),
        Some(Node::Boolean(b)) => Some(DefArg::Bool(*b)),
        Some(Node::String(s)) => Some(DefArg::Str(s.clone())),
        Some(Node::TypeName(t)) => Some(DefArg::Str(t.names.join("."))),
        Some(Node::List(l)) => Some(DefArg::Str(names_of(&Node::List(l.clone())).join("."))),
        Some(Node::AStar) => Some(DefArg::Str("*".into())),
        Some(_) => return Err(not_supported("this option value")),
    };
    Ok(dict::DefElem {
        name: d.defname.clone(),
        arg,
    })
}

/// `defGetQualifiedName`.
fn def_qualified_name(d: &ast::DefElem) -> Result<Vec<String>> {
    match &d.arg {
        Some(Node::TypeName(t)) => Ok(t.names.clone()),
        Some(Node::String(s)) => Ok(vec![s.clone()]),
        Some(Node::List(_)) => Ok(names_of(d.arg.as_ref().unwrap())),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "argument of %s must be a name", &d.defname
        )),
    }
}

fn tsearch_dir(ctx: &QueryCtx) -> std::path::PathBuf {
    ctx.guc
        .guc()
        .share_dir()
        .map(|d| d.join("tsearch_data"))
        .or_else(DictEnv::find_stock_dir)
        .unwrap_or_default()
}

/// `verify_dictoptions`: run the template's init method on the options.
fn verify_options(cx: &Cx, ctx: &QueryCtx, template: Oid, opts: &[dict::DefElem]) -> Result<()> {
    let t = cx.cat.ts_template_by_oid(template).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for text search template %u", template
        )
    })?;
    if t.tmplinit == 0 {
        if !opts.is_empty() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "text search template \"%s\" does not accept options",
                t.tmplname.as_str()
            ));
        }
        return Ok(());
    }
    let init = cx
        .cat
        .proc(t.tmplinit)
        .map(|p| p.prosrc.clone())
        .unwrap_or_default();
    let dir = tsearch_dir(ctx);
    let cache = cx.cat.ts_cache(&dir);
    let lookup = |name: &str| {
        let parts: Vec<String> = name.split('.').map(String::from).collect();
        let oid = lookup_dict_oid(cx, &parts)?;
        cache.dictionary(oid)
    };
    let env = DictEnv {
        tsearch_data: dir.clone(),
        lookup_dict: &lookup,
    };
    Dictionary::init(&init, opts, &env, cx.cat.ts_ext_init(t.tmplinit)).map(drop)
}

fn lookup_dict_oid(cx: &Cx, names: &[String]) -> Result<Oid> {
    Ok(lookup(cx, PG_TS_DICT, names, false)?.unwrap())
}

fn serialize(opts: &[dict::DefElem]) -> Result<Option<String>> {
    if opts.is_empty() {
        Ok(None)
    } else {
        dict::serialize_deflist(opts).map(Some)
    }
}

// --- dictionaries ----------------------------------------------------------

fn define_dictionary(cx: &Cx, ctx: &QueryCtx, d: &ast::DefineStmt) -> Result<CatalogSnapshot> {
    let (ns, name) = creation_namespace(cx, &d.defnames)?;
    check_schema_create(cx.cat, ctx, ns)?;
    let mut template = 0;
    let mut opts = Vec::new();
    for def in &d.definition {
        if def.defname == "template" {
            let names = def_qualified_name(def)?;
            template = lookup(cx, PG_TS_TEMPLATE, &names, false)?.unwrap();
        } else {
            opts.push(to_dict_elem(def)?);
        }
    }
    if template == 0 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "text search template is required"
        ));
    }
    verify_options(cx, ctx, template, &opts)?;
    let ser = serialize(&opts)?;
    cx.cat
        .ts_dict_insert(ctx.xact, &name, ns, ctx.role, template, ser.as_deref())
        .map(|r| r.1)
}

fn alter_dictionary(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterTSDictionaryStmt,
) -> Result<CatalogSnapshot> {
    let id = lookup(cx, PG_TS_DICT, &a.dictname, false)?.unwrap();
    let row = cx.cat.ts_dict_by_oid(id).unwrap();
    check_owner(ctx, PG_TS_DICT, row.dictowner, &a.dictname)?;
    let mut opts = match &row.dictinitoption {
        Some(o) => dict::deserialize_deflist(o.as_bytes())?,
        None => Vec::new(),
    };
    for def in &a.options {
        opts.retain(|o| o.name != def.defname);
        if def.arg.is_some() {
            opts.push(to_dict_elem(def)?);
        }
    }
    verify_options(cx, ctx, row.dicttemplate, &opts)?;
    let ser = serialize(&opts)?;
    cx.cat.ts_dict_set_options(ctx.xact, id, ser.as_deref())
}

// --- templates and parsers -------------------------------------------------

fn func_sig(cx: &Cx, names: &[String], args: &[Oid]) -> String {
    let a: Vec<String> = args.iter().map(|&t| cx.format_type(t)).collect();
    format!("{}({})", name_list(names), a.join(", "))
}

/// `get_ts_template_func` / `get_ts_parser_func`.
fn support_func(cx: &Cx, def: &ast::DefElem, args: &[Oid], ret: Oid) -> Result<Oid> {
    let names = def_qualified_name(def)?;
    let f = lookup_func_name(cx, &names, args, false)?.unwrap();
    if rettype(cx.cat, f) != ret {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "function %s should return type %s",
            func_sig(cx, &names, args),
            cx.format_type(ret)
        ));
    }
    Ok(f)
}

fn define_template(cx: &Cx, ctx: &QueryCtx, d: &ast::DefineStmt) -> Result<CatalogSnapshot> {
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to create text search templates"
        ));
    }
    let (ns, name) = creation_namespace(cx, &d.defnames)?;
    let (mut init, mut lexize) = (0, 0);
    for def in &d.definition {
        match def.defname.as_str() {
            "init" => init = support_func(cx, def, &[INTERNAL], INTERNAL)?,
            "lexize" => lexize = support_func(cx, def, &[INTERNAL; 4], INTERNAL)?,
            n => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "text search template parameter \"%s\" not recognized", n
                ));
            }
        }
    }
    if lexize == 0 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "text search template lexize method is required"
        ));
    }
    cx.cat
        .ts_template_insert(ctx.xact, &name, ns, init, lexize)
        .map(|r| r.1)
}

fn define_parser(cx: &Cx, ctx: &QueryCtx, d: &ast::DefineStmt) -> Result<CatalogSnapshot> {
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to create text search parsers"
        ));
    }
    let (ns, name) = creation_namespace(cx, &d.defnames)?;
    // start, gettoken, end, headline, lextypes
    let mut f = [0; 5];
    for def in &d.definition {
        let (i, args, ret): (usize, &[Oid], Oid) = match def.defname.as_str() {
            "start" => (0, &[INTERNAL, INT4], INTERNAL),
            "gettoken" => (1, &[INTERNAL, INTERNAL, INTERNAL], INTERNAL),
            "end" => (2, &[INTERNAL], VOID),
            "headline" => (3, &[INTERNAL, INTERNAL, TSQUERY], INTERNAL),
            "lextypes" => (4, &[INTERNAL], INTERNAL),
            n => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "text search parser parameter \"%s\" not recognized", n
                ));
            }
        };
        f[i] = support_func(cx, def, args, ret)?;
    }
    for (i, what) in [(0, "start"), (1, "gettoken"), (2, "end"), (4, "lextypes")] {
        if f[i] == 0 {
            return Err(match what {
                "start" => error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "text search parser start method is required"
                ),
                "gettoken" => error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "text search parser gettoken method is required"
                ),
                "end" => error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "text search parser end method is required"
                ),
                _ => error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "text search parser lextypes method is required"
                ),
            });
        }
    }
    cx.cat.ts_parser_insert(ctx.xact, &name, ns, f).map(|r| r.1)
}

// --- configurations --------------------------------------------------------

fn define_configuration(cx: &Cx, ctx: &QueryCtx, d: &ast::DefineStmt) -> Result<CatalogSnapshot> {
    let (ns, name) = creation_namespace(cx, &d.defnames)?;
    check_schema_create(cx.cat, ctx, ns)?;
    let (mut source, mut prs) = (0, 0);
    for def in &d.definition {
        match def.defname.as_str() {
            "parser" => prs = lookup(cx, PG_TS_PARSER, &def_qualified_name(def)?, false)?.unwrap(),
            "copy" => source = lookup(cx, PG_TS_CONFIG, &def_qualified_name(def)?, false)?.unwrap(),
            n => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "text search configuration parameter \"%s\" not recognized", n
                ));
            }
        }
    }
    if source != 0 && prs != 0 {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "cannot specify both PARSER and COPY options"
        ));
    }
    if source != 0 {
        prs = cx.cat.ts_config_by_oid(source).map_or(0, |c| c.cfgparser);
    }
    if prs == 0 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "text search parser is required"
        ));
    }
    cx.cat
        .ts_config_insert(
            ctx.xact,
            &name,
            ns,
            ctx.role,
            prs,
            (source != 0).then_some(source),
        )
        .map(|r| r.1)
}

/// `getTokenTypes`: unique token type numbers of `names`, in order.
fn token_types(prs: Oid, names: &[String]) -> Result<Vec<(i32, String)>> {
    let mut out: Vec<(i32, String)> = Vec::new();
    if names.is_empty() {
        return Ok(out);
    }
    if prs != DEFAULT_PARSER {
        return Err(not_supported(
            "token types of a user-defined text search parser",
        ));
    }
    for n in names {
        if out.iter().any(|(_, o)| o == n) {
            continue;
        }
        match TOK_ALIAS.iter().skip(1).position(|a| a == n) {
            Some(i) => out.push((i as i32 + 1, n.clone())),
            None => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "token type \"%s\" does not exist",
                    n.as_str()
                ));
            }
        }
    }
    Ok(out)
}

fn alter_configuration(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterTSConfigurationStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let id = lookup(cx, PG_TS_CONFIG, &a.cfgname, false)?.unwrap();
    let cfg = cx.cat.ts_config_by_oid(id).unwrap();
    check_owner(ctx, PG_TS_CONFIG, cfg.cfgowner, &a.cfgname)?;
    let mut maps = cx.cat.ts_config_maps(id);
    let tokens = token_types(cfg.cfgparser, &a.tokentype)?;
    let has_tok = |t: i32| tokens.iter().any(|(n, _)| *n == t);
    if !a.dicts.is_empty() {
        if a.override_ {
            maps.retain(|m| !has_tok(m.0));
        }
        let mut dicts = Vec::new();
        for names in &a.dicts {
            dicts.push(lookup(cx, PG_TS_DICT, names, false)?.unwrap());
        }
        if a.replace {
            let (old, new) = (dicts[0], dicts[1]);
            for m in maps.iter_mut() {
                if (tokens.is_empty() || has_tok(m.0)) && m.2 == old {
                    m.2 = new;
                }
            }
        } else {
            for (tok, _) in &tokens {
                for (j, d) in dicts.iter().enumerate() {
                    let seq = j as i32 + 1;
                    if maps.iter().any(|m| m.0 == *tok && m.1 == seq) {
                        let mut e = error!(
                            sqlstate::UNIQUE_VIOLATION,
                            "duplicate key value violates unique constraint \"%s\"",
                            "pg_ts_config_map_index"
                        )
                        .detail(
                            "Key (mapcfg, maptokentype, mapseqno)=(%u, %d, %d) already exists.",
                            args![id, *tok, seq],
                        );
                        e.schema = Some("pg_catalog".into());
                        e.table = Some("pg_ts_config_map".into());
                        e.constraint = Some("pg_ts_config_map_index".into());
                        return Err(e);
                    }
                    maps.push((*tok, seq, *d));
                }
            }
        }
    } else if !a.tokentype.is_empty() {
        for (tok, name) in &tokens {
            if maps.iter().any(|m| m.0 == *tok) {
                maps.retain(|m| m.0 != *tok);
            } else if !a.missing_ok {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "mapping for token type \"%s\" does not exist",
                    name.as_str()
                ));
            } else {
                notices.push(skip(
                    "mapping for token type \"%s\" does not exist, skipping",
                    args![name.clone()],
                ));
            }
        }
    }
    cx.cat.ts_config_set_map(ctx.xact, id, &maps)
}

// --- DROP ------------------------------------------------------------------

fn drop_objects(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let class = class_of(s.remove_type).unwrap();
    let mut roots = Vec::new();
    for obj in &s.objects {
        let names = names_of(obj);
        match lookup(cx, class, &names, s.missing_ok)? {
            Some(id) => {
                let (_, _, owner) = row_info(cx.cat, class, id);
                check_owner(ctx, class, owner, &names)?;
                if !roots.contains(&(class, id, 0)) {
                    roots.push((class, id, 0));
                }
            }
            None => notices.push(match schema_missing(cx, &names) {
                Some(sch) => skip("schema \"%s\" does not exist, skipping", args![sch]),
                None => match class {
                    PG_TS_DICT => skip(
                        "text search dictionary \"%s\" does not exist, skipping",
                        args![name_list(&names)],
                    ),
                    PG_TS_CONFIG => skip(
                        "text search configuration \"%s\" does not exist, skipping",
                        args![name_list(&names)],
                    ),
                    PG_TS_TEMPLATE => skip(
                        "text search template \"%s\" does not exist, skipping",
                        args![name_list(&names)],
                    ),
                    _ => skip(
                        "text search parser \"%s\" does not exist, skipping",
                        args![name_list(&names)],
                    ),
                },
            }),
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        s.behavior == DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

// --- descriptions ----------------------------------------------------------

/// `getObjectDescription` of a text search object.
pub(crate) fn describe(cx: &Cx, class: Oid, obj: Oid) -> Msg {
    let cat = cx.cat;
    let id = match class {
        PG_TS_DICT => "text search dictionary %s",
        PG_TS_CONFIG => "text search configuration %s",
        PG_TS_TEMPLATE => "text search template %s",
        _ => "text search parser %s",
    };
    let (name, ns, _) = row_info(cat, class, obj);
    if name.is_empty() {
        return Msg {
            id: match class {
                PG_TS_DICT => "text search dictionary %u",
                PG_TS_CONFIG => "text search configuration %u",
                PG_TS_TEMPLATE => "text search template %u",
                _ => "text search parser %u",
            },
            args: args![obj],
        };
    }
    let visible = find(cat, cx, class, std::slice::from_ref(&name))
        .ok()
        .flatten()
        == Some(obj);
    let q = |s: &str| String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned();
    let shown = if visible {
        q(&name)
    } else {
        let nsp = cat.namespace(ns).map_or("", |n| n.nspname.as_str());
        format!("{}.{}", q(nsp), q(&name))
    };
    let _ = kind_name;
    Msg {
        id,
        args: args![shown],
    }
}

#[allow(unused_imports)]
use Arg as _;
