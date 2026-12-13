//! Object identification (src/backend/catalog/objectaddress.c
//! `getObjectTypeDescription`, `getObjectIdentityParts`,
//! `pg_identify_object`, `pg_identify_object_as_address`,
//! `pg_get_object_address`), for the classes this server has.

use crate::analyze::format_type_be;
use catalog::{CatalogSnapshot, SearchPath};
use storage::Oid;

pub(crate) type ObjAddr = (Oid, Oid, i32);

/// What `pg_identify_object` and `pg_identify_object_as_address` report.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ident {
    pub type_desc: String,
    /// `schema` and `name` of `pg_identify_object`.
    pub schema: Option<String>,
    pub name: Option<String>,
    pub identity: String,
    pub names: Vec<String>,
    pub args: Vec<String>,
}

fn q(s: &str) -> String {
    guc::quote_identifier(s, false)
}

fn qq(schema: &str, name: &str) -> String {
    format!("{}.{}", q(schema), q(name))
}

/// A search path that makes nothing visible: every name comes out qualified.
fn nopath() -> SearchPath {
    SearchPath {
        path: Vec::new(),
        creation: None,
        temp_creation_pending: false,
        temp: None,
        role: 0,
        backend: None,
    }
}

/// `format_type_be_qualified`.
pub(crate) fn type_q(cat: &CatalogSnapshot, t: Oid) -> String {
    format_type_be(cat, &nopath(), t)
}

/// `get_namespace_name_or_temp`.
fn nsp_name(cat: &CatalogSnapshot, temp: Option<Oid>, nsp: Oid) -> Option<String> {
    if temp == Some(nsp) {
        return Some("pg_temp".into());
    }
    cat.namespace(nsp).map(|n| n.nspname.clone())
}

/// `getRelationIdentity`: `(identity, [schema, name])`.
fn relation_identity(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    relid: Oid,
) -> Option<(String, Vec<String>)> {
    let r = cat.rel(relid)?;
    let s = nsp_name(cat, temp, r.relnamespace)?;
    Some((qq(&s, &r.relname), vec![s, r.relname.clone()]))
}

fn opfamily_identity(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    f: Oid,
) -> Option<(String, Vec<String>)> {
    let o = cat.opfamily(f)?;
    let am = cat.am(o.opfmethod)?;
    let s = nsp_name(cat, temp, o.opfnamespace)?;
    Some((
        format!("{} USING {}", qq(&s, &o.opfname), q(&am.amname)),
        vec![am.amname.clone(), s, o.opfname.clone()],
    ))
}

/// `getObjectTypeDescription` and `getObjectIdentityParts` with the
/// schema and name columns of `pg_identify_object`; `None` if the object
/// doesn't exist or is of a class we don't know.
pub(crate) fn identify(cat: &CatalogSnapshot, temp: Option<Oid>, a: ObjAddr) -> Option<Ident> {
    use catalog::*;
    let (class, obj, sub) = a;
    let nsp = |n: Oid| nsp_name(cat, temp, n);
    let mut id = Ident::default();
    match class {
        PG_CLASS_RELID => {
            let r = cat.rel(obj)?;
            let kind = match r.relkind {
                b'r' | b'p' => "table",
                b'i' | b'I' => "index",
                b'S' => "sequence",
                b't' => "toast table",
                b'v' => "view",
                b'm' => "materialized view",
                b'c' => "composite type",
                b'f' => "foreign table",
                _ => "relation",
            };
            id.type_desc = if sub != 0 {
                format!("{kind} column")
            } else {
                kind.to_string()
            };
            let attr = if sub != 0 {
                Some(cat.attribute(obj, sub as i16)?.attname.clone())
            } else {
                None
            };
            let (mut ident, mut names) = relation_identity(cat, temp, obj)?;
            if let Some(a) = attr {
                ident = format!("{ident}.{}", q(&a));
                names.push(a);
            }
            id.schema = nsp(r.relnamespace);
            id.name = Some(r.relname.clone());
            id.identity = ident;
            id.names = names;
        }
        PG_PROC_RELID => {
            let p = cat.proc(obj)?;
            id.type_desc = match p.prokind {
                b'p' => "procedure",
                b'a' => "aggregate",
                _ => "function",
            }
            .into();
            let s = nsp(p.pronamespace)?;
            let args: Vec<String> = p.proargtypes.iter().map(|&t| type_q(cat, t)).collect();
            id.identity = format!("{}({})", qq(&s, &p.proname), args.join(","));
            id.schema = Some(s.clone());
            id.names = vec![s, p.proname.clone()];
            id.args = args;
        }
        PG_TYPE_RELID => {
            let t = cat.typ(obj)?;
            id.type_desc = "type".into();
            id.identity = type_q(cat, obj);
            // get_namespace_name_or_temp
            if let Some(tn) = temp.and_then(|t| cat.namespace(t))
                && t.typnamespace == tn.oid
            {
                let pre = format!("{}.", q(&tn.nspname));
                if let Some(rest) = id.identity.strip_prefix(&pre) {
                    id.identity = format!("pg_temp.{rest}");
                }
            }
            id.names = vec![id.identity.clone()];
            id.schema = nsp(t.typnamespace);
            id.name = Some(t.typname.clone());
        }
        PG_CAST => {
            let c = cat.rows.cast.iter().find(|c| c.oid == obj)?;
            id.type_desc = "cast".into();
            let (s, t) = (type_q(cat, c.castsource), type_q(cat, c.casttarget));
            id.identity = format!("({s} AS {t})");
            id.names = vec![s];
            id.args = vec![t];
        }
        PG_TRANSFORM => {
            let t = cat.transform(obj)?;
            id.type_desc = "transform".into();
            let (ty, lang) = (
                type_q(cat, t.trftype),
                cat.language(t.trflang)?.lanname.clone(),
            );
            id.identity = format!("for {ty} language {lang}");
            id.names = vec![ty];
            id.args = vec![lang];
        }
        PG_COLLATION => {
            let c = cat.collation(obj)?;
            id.type_desc = "collation".into();
            let s = nsp(c.collnamespace)?;
            id.identity = qq(&s, &c.collname);
            id.schema = Some(s.clone());
            id.name = Some(c.collname.clone());
            id.names = vec![s, c.collname.clone()];
        }
        PG_CONVERSION => {
            let c = cat.conversion(obj)?;
            id.type_desc = "conversion".into();
            let s = nsp(c.connamespace)?;
            id.identity = qq(&s, &c.conname);
            id.schema = Some(s.clone());
            id.name = Some(c.conname.clone());
            id.names = vec![s, c.conname.clone()];
        }
        PG_CONSTRAINT => {
            let c = cat.constraint(obj)?;
            if c.conrelid != 0 {
                id.type_desc = "table constraint".into();
                let (ri, mut names) = relation_identity(cat, temp, c.conrelid)?;
                id.identity = format!("{} on {ri}", q(&c.conname));
                names.push(c.conname.clone());
                id.names = names;
            } else {
                id.type_desc = "domain constraint".into();
                let d = identify(cat, temp, (PG_TYPE_RELID, c.contypid, 0))?;
                id.identity = format!("{} on {}", q(&c.conname), d.identity);
                id.names = d.names;
                id.args = vec![c.conname.clone()];
            }
            id.schema = nsp(c.connamespace);
        }
        PG_ATTRDEF => {
            let d = cat.rows.attrdef.iter().find(|d| d.oid == obj)?;
            id.type_desc = "default value".into();
            let col = identify(cat, temp, (PG_CLASS_RELID, d.adrelid, d.adnum as i32))?;
            id.identity = format!("for {}", col.identity);
            id.names = col.names;
        }
        PG_LANGUAGE_RELID => {
            let l = cat.language(obj)?;
            id.type_desc = "language".into();
            id.identity = q(&l.lanname);
            id.names = vec![l.lanname.clone()];
            id.name = Some(l.lanname.clone());
        }
        PG_OPERATOR => {
            let o = cat.oper(obj)?;
            id.type_desc = "operator".into();
            let s = nsp(o.oprnamespace)?;
            let t = |t: Oid| {
                if t == 0 {
                    "NONE".to_string()
                } else {
                    type_q(cat, t)
                }
            };
            let (l, r) = (t(o.oprleft), t(o.oprright));
            id.identity = format!("{}.{}({l},{r})", q(&s), o.oprname);
            id.schema = Some(s.clone());
            id.names = vec![s, o.oprname.clone()];
            id.args = vec![l, r];
        }
        PG_OPCLASS => {
            let o = cat.opclass(obj)?;
            let am = cat.am(o.opcmethod)?;
            id.type_desc = "operator class".into();
            let s = nsp(o.opcnamespace)?;
            id.identity = format!("{} USING {}", qq(&s, &o.opcname), q(&am.amname));
            id.schema = Some(s.clone());
            id.name = Some(o.opcname.clone());
            id.names = vec![am.amname.clone(), s, o.opcname.clone()];
        }
        PG_OPFAMILY => {
            let o = cat.opfamily(obj)?;
            id.type_desc = "operator family".into();
            let (ident, names) = opfamily_identity(cat, temp, obj)?;
            id.identity = ident;
            id.names = names;
            id.schema = nsp(o.opfnamespace);
            id.name = Some(o.opfname.clone());
        }
        PG_AM => {
            let am = cat.am(obj)?;
            id.type_desc = "access method".into();
            id.identity = q(&am.amname);
            id.names = vec![am.amname.clone()];
            id.name = Some(am.amname.clone());
        }
        PG_REWRITE_RELID => {
            let r = cat.rows.rewrite.iter().find(|r| r.oid == obj)?;
            id.type_desc = "rule".into();
            let (ri, mut names) = relation_identity(cat, temp, r.ev_class)?;
            id.identity = format!("{} on {ri}", q(&r.rulename));
            names.push(r.rulename.clone());
            id.names = names;
        }
        PG_TRIGGER => {
            let t = cat.trigger(obj)?;
            id.type_desc = "trigger".into();
            let (ri, mut names) = relation_identity(cat, temp, t.tgrelid)?;
            id.identity = format!("{} on {ri}", q(&t.tgname));
            names.push(t.tgname.clone());
            id.names = names;
        }
        PG_NAMESPACE_RELID => {
            let n = nsp(obj)?;
            id.type_desc = "schema".into();
            id.identity = q(&n);
            id.name = Some(cat.namespace(obj)?.nspname.clone());
            id.names = vec![n];
        }
        PG_TS_PARSER | PG_TS_DICT | PG_TS_TEMPLATE | PG_TS_CONFIG => {
            let (desc, n, name) = match class {
                PG_TS_PARSER => {
                    let r = cat.rows.ts_parser.iter().find(|r| r.oid == obj)?;
                    ("text search parser", r.prsnamespace, r.prsname.clone())
                }
                PG_TS_DICT => {
                    let r = cat.rows.ts_dict.iter().find(|r| r.oid == obj)?;
                    (
                        "text search dictionary",
                        r.dictnamespace,
                        r.dictname.clone(),
                    )
                }
                PG_TS_TEMPLATE => {
                    let r = cat.rows.ts_template.iter().find(|r| r.oid == obj)?;
                    ("text search template", r.tmplnamespace, r.tmplname.clone())
                }
                _ => {
                    let r = cat.rows.ts_config.iter().find(|r| r.oid == obj)?;
                    (
                        "text search configuration",
                        r.cfgnamespace,
                        r.cfgname.clone(),
                    )
                }
            };
            id.type_desc = desc.into();
            let s = nsp(n)?;
            id.identity = qq(&s, &name);
            id.schema = Some(s.clone());
            id.names = vec![s, name.clone()];
            id.name = Some(name);
        }
        PG_FOREIGN_DATA_WRAPPER => {
            let f = cat.fdw_by_oid(obj)?;
            id.type_desc = "foreign-data wrapper".into();
            id.identity = q(&f.fdwname);
            id.names = vec![f.fdwname.clone()];
            id.name = Some(f.fdwname.clone());
        }
        PG_FOREIGN_SERVER => {
            let f = cat.server_by_oid(obj)?;
            id.type_desc = "server".into();
            id.identity = q(&f.srvname);
            id.names = vec![f.srvname.clone()];
            id.name = Some(f.srvname.clone());
        }
        PG_USER_MAPPING => {
            let u = cat.user_mapping_by_oid(obj)?;
            let srv = cat.server_by_oid(u.umserver)?;
            id.type_desc = "user mapping".into();
            let user = if u.umuser == 0 {
                "public".to_string()
            } else {
                cat.authid(u.umuser)?.rolname.clone()
            };
            id.identity = format!("{} on server {}", q(&user), srv.srvname);
            id.names = vec![user];
            id.args = vec![srv.srvname.clone()];
        }
        PG_EXTENSION => {
            let e = cat.extension_by_oid(obj)?;
            id.type_desc = "extension".into();
            id.identity = q(&e.extname);
            id.names = vec![e.extname.clone()];
            id.name = Some(e.extname.clone());
        }
        PG_EVENT_TRIGGER => {
            let e = cat.event_trigger(obj)?;
            id.type_desc = "event trigger".into();
            id.identity = q(&e.evtname);
            id.names = vec![e.evtname.clone()];
            id.name = Some(e.evtname.clone());
        }
        PG_STATISTIC_EXT => {
            let s = cat.statext(obj)?;
            id.type_desc = "statistics object".into();
            let n = nsp(s.stxnamespace)?;
            id.identity = qq(&n, &s.stxname);
            id.schema = Some(n.clone());
            id.names = vec![n, s.stxname.clone()];
            id.name = Some(s.stxname.clone());
        }
        PG_POLICY => {
            let p = cat.rows.policy.iter().find(|p| p.oid == obj)?;
            id.type_desc = "policy".into();
            let (ri, mut names) = relation_identity(cat, temp, p.polrelid)?;
            id.identity = format!("{} on {ri}", q(&p.polname));
            names.push(p.polname.clone());
            id.names = names;
        }
        // objectaddress.c getObjectTypeDescription / getObjectIdentityParts
        PG_PUBLICATION => {
            let p = cat.publication_by_oid(obj)?;
            id.type_desc = "publication".into();
            id.identity = q(&p.pubname);
            id.names = vec![p.pubname.clone()];
            id.name = Some(p.pubname.clone());
        }
        PG_PUBLICATION_NAMESPACE => {
            let p = cat.publication_namespace_by_oid(obj)?;
            let pubname = cat.publication_by_oid(p.pnpubid)?.pubname.clone();
            let n = cat.namespace(p.pnnspid)?.nspname.clone();
            id.type_desc = "publication namespace".into();
            id.identity = format!("{n} in publication {pubname}");
            id.names = vec![n];
            id.args = vec![pubname];
        }
        PG_PUBLICATION_REL => {
            let p = cat.publication_rel_by_oid(obj)?;
            let pubname = cat.publication_by_oid(p.prpubid)?.pubname.clone();
            let (ri, names) = relation_identity(cat, temp, p.prrelid)?;
            id.type_desc = if p.prexcept {
                "publication excluded relation"
            } else {
                "publication relation"
            }
            .into();
            id.identity = format!(
                "{ri} {} publication {pubname}",
                if p.prexcept { "excluded from" } else { "in" }
            );
            id.names = names;
            id.args = vec![pubname];
        }
        PG_AMOP | PG_AMPROC => {
            // amop: "operator %d (%s, %s) of %s"; amproc: "function ..."
            let (fam, l, r, num, what) = if class == PG_AMOP {
                let a = cat.amop_by_id(obj)?;
                (
                    a.amopfamily,
                    a.amoplefttype,
                    a.amoprighttype,
                    a.amopstrategy,
                    "operator",
                )
            } else {
                let a = cat.amproc_by_id(obj)?;
                (
                    a.amprocfamily,
                    a.amproclefttype,
                    a.amprocrighttype,
                    a.amprocnum,
                    "function",
                )
            };
            id.type_desc = format!("{what} of access method");
            let (fi, mut names) = opfamily_identity(cat, temp, fam)?;
            let (lt, rt) = (type_q(cat, l), type_q(cat, r));
            id.identity = format!("{what} {num} ({lt}, {rt}) of {fi}");
            names.push(num.to_string());
            id.names = names;
            id.args = vec![lt, rt];
        }
        PG_DEFAULT_ACL => {
            let d = cat.rows.default_acl.iter().find(|d| d.oid == obj)?;
            id.type_desc = "default acl".into();
            let user = cat.authid(d.defaclrole)?.rolname.clone();
            let mut ident = format!("for role {}", q(&user));
            id.names = vec![user];
            if d.defaclnamespace != 0 {
                let s = nsp(d.defaclnamespace)?;
                ident = format!("{ident} in schema {}", q(&s));
                id.names.push(s);
            }
            ident.push_str(match d.defaclobjtype {
                b'r' => " on tables",
                b'S' => " on sequences",
                b'f' => " on functions",
                b'T' => " on types",
                b'n' => " on schemas",
                b'L' => " on large objects",
                _ => "",
            });
            id.identity = ident;
            id.args = vec![(d.defaclobjtype as char).to_string()];
        }
        PG_SUBSCRIPTION => {
            let s = cat.subscription_by_oid(obj)?;
            id.type_desc = "subscription".into();
            id.identity = q(&s.subname);
            id.names = vec![s.subname.clone()];
            id.name = Some(s.subname.clone());
        }
        // getObjectIdentityParts OCLASS_PARAMETER_ACL: the raw parameter name
        PG_PARAMETER_ACL => {
            let p = cat.rows.parameter_acl.iter().find(|p| p.oid == obj)?;
            id.type_desc = "parameter ACL".into();
            id.identity = p.parname.clone();
            id.names = vec![p.parname.clone()];
        }
        1260 => {
            let r = cat.authid(obj)?;
            id.type_desc = "role".into();
            id.identity = q(&r.rolname);
            id.names = vec![r.rolname.clone()];
            id.name = Some(r.rolname.clone());
        }
        PG_DATABASE_RELID => {
            let d = cat.database(obj)?;
            id.type_desc = "database".into();
            id.identity = q(&d.datname);
            id.names = vec![d.datname.clone()];
            id.name = Some(d.datname.clone());
        }
        _ => return None,
    }
    Some(id)
}

pub(crate) const PG_REWRITE_RELID: Oid = 2618;
pub(crate) const PG_CAST: Oid = 2605;
pub(crate) const PG_CONSTRAINT: Oid = 2606;
pub(crate) const PG_ATTRDEF: Oid = 2604;
const PG_AUTH_MEMBERS: Oid = 1261;

/// `getObjectTypeDescription` with `missing_ok`: the type of an object that
/// may not exist (a missing relation is "relation", a missing procedure a
/// "routine"); `None` for a class we don't know.
pub(crate) fn type_description(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    a: ObjAddr,
) -> Option<String> {
    use catalog::*;
    let (class, obj, sub) = a;
    if let Some(i) = identify(cat, temp, a) {
        return Some(i.type_desc);
    }
    if class == PG_CLASS_RELID {
        return Some(match identify(cat, temp, (class, obj, 0)) {
            Some(i) if sub != 0 => format!("{} column", i.type_desc),
            Some(i) => i.type_desc,
            None => "relation".into(),
        });
    }
    Some(
        match class {
            PG_PROC_RELID => "routine",
            PG_TYPE_RELID => "type",
            PG_CAST => "cast",
            PG_COLLATION => "collation",
            PG_CONSTRAINT => "constraint",
            PG_CONVERSION => "conversion",
            PG_ATTRDEF => "default value",
            PG_LANGUAGE_RELID => "language",
            PG_LARGEOBJECT => "large object",
            PG_OPERATOR => "operator",
            PG_OPCLASS => "operator class",
            PG_OPFAMILY => "operator family",
            PG_AM => "access method",
            PG_AMOP => "operator of access method",
            PG_AMPROC => "function of access method",
            PG_REWRITE_RELID => "rule",
            PG_TRIGGER => "trigger",
            PG_NAMESPACE_RELID => "schema",
            PG_STATISTIC_EXT => "statistics object",
            PG_TS_PARSER => "text search parser",
            PG_TS_DICT => "text search dictionary",
            PG_TS_TEMPLATE => "text search template",
            PG_TS_CONFIG => "text search configuration",
            1260 => "role",
            PG_AUTH_MEMBERS => "role membership",
            PG_DATABASE_RELID => "database",
            PG_TABLESPACE_RELID => "tablespace",
            PG_FOREIGN_DATA_WRAPPER => "foreign-data wrapper",
            PG_FOREIGN_SERVER => "server",
            PG_USER_MAPPING => "user mapping",
            PG_DEFAULT_ACL => "default acl",
            PG_EXTENSION => "extension",
            PG_EVENT_TRIGGER => "event trigger",
            PG_PARAMETER_ACL => "parameter ACL",
            PG_POLICY => "policy",
            PG_PUBLICATION => "publication",
            PG_PUBLICATION_NAMESPACE => "publication namespace",
            PG_PUBLICATION_REL => "publication relation",
            PG_SUBSCRIPTION => "subscription",
            PG_TRANSFORM => "transform",
            _ => return None,
        }
        .into(),
    )
}

/// The namespace of an object (`get_object_attnum_namespace`, and for the
/// defaults, triggers and policies of a table, the table's).
pub(crate) fn object_namespace(cat: &CatalogSnapshot, a: ObjAddr) -> Option<Oid> {
    use catalog::*;
    let rel = |r: Oid| cat.rel(r).map(|r| r.relnamespace);
    match a.0 {
        PG_CLASS_RELID => rel(a.1),
        PG_PROC_RELID => cat.proc(a.1).map(|p| p.pronamespace),
        PG_TYPE_RELID => cat.typ(a.1).map(|t| t.typnamespace),
        PG_COLLATION => cat.collation(a.1).map(|c| c.collnamespace),
        PG_CONVERSION => cat.conversion(a.1).map(|c| c.connamespace),
        PG_CONSTRAINT => cat.constraint(a.1).map(|c| c.connamespace),
        PG_OPERATOR => cat.oper(a.1).map(|o| o.oprnamespace),
        PG_OPCLASS => cat.opclass(a.1).map(|o| o.opcnamespace),
        PG_OPFAMILY => cat.opfamily(a.1).map(|o| o.opfnamespace),
        PG_TS_PARSER => cat
            .rows
            .ts_parser
            .iter()
            .find(|r| r.oid == a.1)
            .map(|r| r.prsnamespace),
        PG_TS_DICT => cat
            .rows
            .ts_dict
            .iter()
            .find(|r| r.oid == a.1)
            .map(|r| r.dictnamespace),
        PG_TS_TEMPLATE => cat
            .rows
            .ts_template
            .iter()
            .find(|r| r.oid == a.1)
            .map(|r| r.tmplnamespace),
        PG_TS_CONFIG => cat
            .rows
            .ts_config
            .iter()
            .find(|r| r.oid == a.1)
            .map(|r| r.cfgnamespace),
        PG_ATTRDEF => cat
            .rows
            .attrdef
            .iter()
            .find(|d| d.oid == a.1)
            .and_then(|d| rel(d.adrelid)),
        PG_STATISTIC_EXT => cat.statext(a.1).map(|s| s.stxnamespace),
        PG_TRIGGER => cat.trigger(a.1).and_then(|t| rel(t.tgrelid)),
        PG_POLICY => cat
            .rows
            .policy
            .iter()
            .find(|p| p.oid == a.1)
            .and_then(|p| rel(p.polrelid)),
        _ => None,
    }
}
