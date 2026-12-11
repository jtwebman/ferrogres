//! Name lookup through `search_path`; matches src/backend/catalog/namespace.c
//! (and parse_type.c `LookupTypeName`/`typenameTypeId`). Names come in as
//! upstream's name lists: `["t"]`, `["s", "t"]` or `["db", "s", "t"]`,
//! already downcased/dequoted by the parser.

use crate::{ACL_USAGE, CatalogSnapshot, PG_CATALOG_NAMESPACE, PG_NAMESPACE_RELID};
use errors::{Result, error, sqlstate};
use storage::Oid;

/// A session's resolved `search_path` (namespace.c's `activeSearchPath` and
/// friends). Computed by [`CatalogSnapshot::search_path`]; recompute it when
/// the GUC, the role, or the catalog snapshot changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPath {
    /// Namespaces in search order, implicit ones (temp, pg_catalog) included.
    pub path: Vec<Oid>,
    /// Where unqualified CREATEs go (`activeCreationNamespace`); `None`
    /// means "no schema has been selected to create in".
    pub creation: Option<Oid>,
    /// `pg_temp` is first in the path but the session has no temp namespace
    /// yet: CREATE must make one (`activeTempCreationPending`).
    pub temp_creation_pending: bool,
    /// The session's temp namespace (`myTempNamespace`), if it has one.
    pub temp: Option<Oid>,
    /// The role it was computed for (USAGE checks of explicit schemas).
    pub role: Oid,
    /// The session's proc number (its temp namespace is `pg_temp_N`, made
    /// or not yet): `isTempNamespace` stays right after a statement makes
    /// the namespace that `temp` (computed before) does not name.
    pub backend: Option<u32>,
}

/// `FuncnameGetCandidates`/`OpernameGetCandidates` result flags (namespace.h
/// `FGC_*`), for picking the error message when nothing matched.
pub mod fgc {
    pub const SCHEMA_GIVEN: u32 = 0x0001;
    pub const SCHEMA_EXISTS: u32 = 0x0002;
    pub const NAME_EXISTS: u32 = 0x0004;
    pub const NAME_VISIBLE: u32 = 0x0008;
    pub const ARGCOUNT_MATCH: u32 = 0x0010;
    pub const ARGNAMES_MATCH: u32 = 0x0020;
    pub const ARGNAMES_NONDUP: u32 = 0x0040;
    pub const ARGNAMES_ALL: u32 = 0x0080;
    pub const ARGNAMES_VALID: u32 = 0x0100;
    pub const VARIADIC_FAIL: u32 = 0x0200;
}

/// One candidate function or operator (`struct _FuncCandidateList`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuncCandidate {
    /// 0 = several functions expand to the same argument list (ambiguous).
    pub oid: Oid,
    /// Position of its namespace in the search path (0 if schema given).
    pub pathpos: usize,
    /// `pronargs`, or the length of `proallargtypes` with OUT arguments.
    pub nominalnargs: usize,
    /// Argument types, `nargs` of them (variadic expanded, defaults added).
    pub args: Vec<Oid>,
    /// How many trailing args become the variadic array.
    pub nvargs: usize,
    /// How many trailing args come from defaults.
    pub ndargs: usize,
    /// Named-notation calls: the parameter index of each call argument
    /// (positional, named, then defaulted); `args` is in this order.
    pub argnumbers: Option<Vec<usize>>,
}

/// Options of `FuncnameGetCandidates`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FuncOpts {
    pub expand_variadic: bool,
    pub expand_defaults: bool,
    pub include_out_arguments: bool,
    pub missing_ok: bool,
}

impl CatalogSnapshot {
    /// Resolve a `search_path` setting for role `roleid`
    /// (`preprocessNamespacePath` + `finalNamespacePath`). `temp` is the
    /// session's temp namespace, if it has made one.
    pub fn search_path(&self, setting: &str, roleid: Oid, temp: Option<Oid>) -> Result<SearchPath> {
        let names = guc::split_identifier_string(setting, b',', self.encoding())
            .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "invalid list syntax"))?;
        let mut path: Vec<Oid> = Vec::new();
        let mut temp_missing = false;
        for name in &names {
            let nsp = match name.as_str() {
                "$user" => self
                    .authid(roleid)
                    .and_then(|r| self.namespace_by_name(&r.rolname))
                    .map(|n| n.oid),
                "pg_temp" => {
                    temp_missing |= temp.is_none() && path.is_empty();
                    temp
                }
                _ => self.namespace_by_name(name).map(|n| n.oid),
            };
            // Only schemas the role may USAGE (recomputeNamespacePath).
            let nsp = nsp.filter(|&n| {
                Some(n) == temp || self.object_aclcheck(PG_NAMESPACE_RELID, n, roleid, ACL_USAGE)
            });
            if let Some(nsp) = nsp.filter(|n| !path.contains(n)) {
                path.push(nsp);
            }
        }
        let creation = path.first().copied();
        if !path.contains(&PG_CATALOG_NAMESPACE) {
            path.insert(0, PG_CATALOG_NAMESPACE);
        }
        if let Some(t) = temp.filter(|t| !path.contains(t)) {
            path.insert(0, t);
        }
        Ok(SearchPath {
            path,
            creation,
            temp_creation_pending: temp_missing,
            temp,
            role: roleid,
            backend: temp.and_then(|t| self.temp_backend(t)),
        })
    }

    /// `DeconstructQualifiedName`: `(schema, object)` from a name list.
    pub fn deconstruct_qualified_name<'a>(
        &self,
        names: &[&'a str],
    ) -> Result<(Option<&'a str>, &'a str)> {
        match *names {
            [obj] => Ok((None, obj)),
            [schema, obj] => Ok((Some(schema), obj)),
            [catalog, schema, obj] => {
                if Some(catalog) != self.database(self.db.oid).map(|d| d.datname.as_str()) {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cross-database references are not implemented: %s",
                        names.join(".")
                    ));
                }
                Ok((Some(schema), obj))
            }
            _ => Err(error!(
                sqlstate::SYNTAX_ERROR,
                "improper qualified name (too many dotted names): %s",
                names.join(".")
            )),
        }
    }

    /// `get_namespace_oid`.
    pub fn get_namespace_oid(&self, name: &str, missing_ok: bool) -> Result<Option<Oid>> {
        match self.namespace_by_name(name) {
            Some(n) => Ok(Some(n.oid)),
            None if missing_ok => Ok(None),
            None => Err(error!(
                sqlstate::UNDEFINED_SCHEMA,
                "schema \"%s\" does not exist", name
            )),
        }
    }

    /// `nsp` is another session's temp namespace, which `role` may not use:
    /// it is bootstrap-superuser-owned with no ACL (pg_namespace_aclmask's
    /// TEMP rule is for the session's own only).
    pub fn others_temp(&self, sp: &SearchPath, nsp: Oid, role: Oid) -> bool {
        self.temp_backend(nsp)
            .is_some_and(|b| sp.temp != Some(nsp) && sp.backend != Some(b))
            && !self.is_superuser(role)
    }

    /// `LookupExplicitNamespace`: a schema named in a qualified name;
    /// `pg_temp` means the session's temp namespace.
    pub fn lookup_explicit_namespace(
        &self,
        sp: &SearchPath,
        name: &str,
        missing_ok: bool,
    ) -> Result<Option<Oid>> {
        if name == "pg_temp"
            && let Some(t) = sp.temp
        {
            return Ok(Some(t));
        }
        let nsp = self.get_namespace_oid(name, missing_ok)?;
        if let Some(n) = nsp
            && (self.others_temp(sp, n, sp.role)
                || !self.object_aclcheck(PG_NAMESPACE_RELID, n, sp.role, ACL_USAGE))
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied for schema %s", name
            ));
        }
        Ok(nsp)
    }

    /// `RelnameGetRelid`: an unqualified relation name through the path.
    pub fn relname_get_relid(&self, sp: &SearchPath, name: &str) -> Option<Oid> {
        sp.path
            .iter()
            .find_map(|&nsp| self.rel_by_name(name, nsp))
            .map(|r| r.oid)
    }

    /// `RangeVarGetRelid`: a relation from `[catalog.][schema.]relname`.
    /// `Ok(None)` only when `missing_ok`.
    pub fn range_var_get_relid(
        &self,
        sp: &SearchPath,
        catalog: Option<&str>,
        schema: Option<&str>,
        relname: &str,
        missing_ok: bool,
    ) -> Result<Option<Oid>> {
        if let Some(cat) = catalog
            && Some(cat) != self.database(self.db.oid).map(|d| d.datname.as_str())
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cross-database references are not implemented: \"%s.%s.%s\"",
                cat,
                schema.unwrap_or_default(),
                relname
            ));
        }
        let relid = match schema {
            Some(s) => self
                .lookup_explicit_namespace(sp, s, missing_ok)?
                .and_then(|nsp| self.rel_by_name(relname, nsp))
                .map(|r| r.oid),
            None => self.relname_get_relid(sp, relname),
        };
        match (relid, schema) {
            (Some(r), _) => Ok(Some(r)),
            (None, _) if missing_ok => Ok(None),
            (None, Some(s)) => Err(error!(
                sqlstate::UNDEFINED_TABLE,
                "relation \"%s.%s\" does not exist", s, relname
            )),
            (None, None) => Err(error!(
                sqlstate::UNDEFINED_TABLE,
                "relation \"%s\" does not exist", relname
            )),
        }
    }

    /// `RelationIsVisible`: found by its unqualified name?
    pub fn relation_is_visible(&self, sp: &SearchPath, relid: Oid) -> bool {
        self.rel(relid)
            .is_some_and(|r| self.relname_get_relid(sp, &r.relname) == Some(relid))
    }

    /// `TypenameGetTypid`: an unqualified type name through the path.
    pub fn typename_get_typid(&self, sp: &SearchPath, name: &str) -> Option<Oid> {
        sp.path
            .iter()
            .find_map(|&nsp| self.typ_by_name(name, nsp))
            .map(|t| t.oid)
    }

    /// `LookupTypeName` for a plain name list (no `%TYPE`); `array` for a
    /// trailing `[]`, which gives the array type. Typmods are the caller's.
    pub fn lookup_type_name(
        &self,
        sp: &SearchPath,
        names: &[&str],
        array: bool,
        missing_ok: bool,
    ) -> Result<Option<Oid>> {
        let (schema, name) = self.deconstruct_qualified_name(names)?;
        let typ = match schema {
            Some(s) => self
                .lookup_explicit_namespace(sp, s, missing_ok)?
                .and_then(|nsp| self.typ_by_name(name, nsp))
                .map(|t| t.oid),
            None => self.typename_get_typid(sp, name),
        };
        Ok(match typ {
            Some(t) if array => self.typ(t).map(|t| t.typarray).filter(|&a| a != 0),
            t => t,
        })
    }

    /// `typenameTypeId`: like [`lookup_type_name`](Self::lookup_type_name)
    /// but a missing or shell type is an error.
    pub fn typename_type_id(&self, sp: &SearchPath, names: &[&str], array: bool) -> Result<Oid> {
        let shown = || names.join(".") + if array { "[]" } else { "" };
        let Some(t) = self.lookup_type_name(sp, names, array, false)? else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "type \"%s\" does not exist",
                shown()
            ));
        };
        if !self.typ(t).is_some_and(|t| t.typisdefined) {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "type \"%s\" is only a shell",
                shown()
            ));
        }
        Ok(t)
    }

    /// `FuncnameGetCandidates` for positional calls: the functions a call
    /// `names(nargs args)` could mean, earlier namespaces hiding identical
    /// signatures in later ones. `nargs: None` = any argument count. Also
    /// returns the `fgc` flags.
    pub fn func_candidates(
        &self,
        sp: &SearchPath,
        names: &[&str],
        nargs: Option<usize>,
        opts: FuncOpts,
    ) -> Result<(Vec<FuncCandidate>, u32)> {
        self.func_candidates_named(sp, names, nargs, &[], opts)
    }

    /// `FuncnameGetCandidates` with `argnames`, the names of the last
    /// `argnames.len()` of the `nargs` call arguments (distinct; empty for
    /// a positional call).
    pub fn func_candidates_named(
        &self,
        sp: &SearchPath,
        names: &[&str],
        nargs: Option<usize>,
        argnames: &[&str],
        opts: FuncOpts,
    ) -> Result<(Vec<FuncCandidate>, u32)> {
        let mut flags = 0;
        let (schema, name) = self.deconstruct_qualified_name(names)?;
        let nsp = match schema {
            Some(s) => {
                flags |= fgc::SCHEMA_GIVEN;
                match self.lookup_explicit_namespace(sp, s, opts.missing_ok)? {
                    Some(n) => Some(n),
                    None => return Ok((Vec::new(), flags)),
                }
            }
            None => None,
        };
        let n = nargs.unwrap_or(0);
        let mut any_special = false;
        // Newest last; reversed at the end, as upstream prepends.
        let mut out: Vec<FuncCandidate> = Vec::new();
        if nsp.is_some() {
            flags |= fgc::SCHEMA_EXISTS;
        }
        for p in self.procs_named(name) {
            flags |= fgc::NAME_EXISTS;
            let pathpos = match nsp {
                Some(nsp) if p.pronamespace != nsp => continue,
                Some(_) => 0,
                None => match sp
                    .path
                    .iter()
                    .position(|&s| s == p.pronamespace && Some(s) != sp.temp)
                {
                    Some(pos) => pos,
                    None => continue,
                },
            };
            flags |= fgc::NAME_VISIBLE;
            let argtypes = match &p.proallargtypes {
                Some(all) if opts.include_out_arguments => all,
                _ => &p.proargtypes,
            };
            let pronargs = argtypes.len();
            let mut argnumbers = None;
            let (variadic, use_defaults);
            if !argnames.is_empty() {
                // Named or mixed notation.
                use_defaults = pronargs > n && opts.expand_defaults;
                if use_defaults && n + (p.pronargdefaults as usize) < pronargs {
                    continue;
                }
                if pronargs != n && !use_defaults {
                    continue;
                }
                flags |= fgc::ARGCOUNT_MATCH;
                let Some(a) = match_named_call(p, n, argnames, opts, pronargs, &mut flags) else {
                    continue;
                };
                // Checked after the name match, for the VARIADIC hint.
                if p.provariadic != 0 && opts.expand_variadic {
                    continue;
                }
                argnumbers = Some(a);
                variadic = false;
                flags |= fgc::ARGNAMES_VALID;
                any_special = true;
            } else {
                variadic = nargs.is_some_and(|n| pronargs <= n)
                    && opts.expand_variadic
                    && p.provariadic != 0;
                any_special |= variadic;
                use_defaults = nargs.is_some_and(|n| pronargs > n) && opts.expand_defaults;
                if use_defaults {
                    if n + (p.pronargdefaults as usize) < pronargs {
                        continue;
                    }
                    any_special = true;
                }
                if nargs.is_some_and(|n| pronargs != n) && !variadic && !use_defaults {
                    continue;
                }
                flags |= fgc::ARGCOUNT_MATCH;
            }
            let effective = pronargs.max(n);
            let mut args = match &argnumbers {
                Some(a) => a.iter().map(|&i| argtypes[i]).collect(),
                None => argtypes.clone(),
            };
            let nvargs = if variadic {
                args.truncate(pronargs - 1);
                args.resize(effective, p.provariadic);
                effective - pronargs + 1
            } else {
                0
            };
            let new = FuncCandidate {
                oid: p.oid,
                pathpos,
                nominalnargs: pronargs,
                args,
                nvargs,
                ndargs: if use_defaults { pronargs - n } else { 0 },
                argnumbers,
            };
            if !out.is_empty() && (any_special || nsp.is_none()) {
                // Conflicts adjoin in index order unless a special match
                // was made; defaulted args don't count.
                let cmp = new.args.len() - new.ndargs;
                let same = |o: &FuncCandidate| {
                    o.args.len() - o.ndargs == cmp && o.args[..cmp] == new.args[..cmp]
                };
                let prev = if any_special {
                    out.iter().rposition(same)
                } else {
                    Some(out.len() - 1).filter(|&i| out[i].args == new.args)
                };
                if let Some(i) = prev {
                    let old = &out[i];
                    let preference = if pathpos != old.pathpos {
                        pathpos as i64 - old.pathpos as i64
                    } else if variadic && old.nvargs == 0 {
                        1
                    } else if !variadic && old.nvargs > 0 {
                        -1
                    } else {
                        0
                    };
                    match preference {
                        1.. => continue,
                        ..0 => _ = out.remove(i),
                        0 => {
                            out[i].oid = 0;
                            continue;
                        }
                    }
                }
            }
            out.push(new);
        }
        out.reverse();
        Ok((out, flags))
    }

    /// `OpernameGetOprid`: the operator `names` with exactly these operand
    /// types (0 for a missing side of a prefix operator), first in path.
    pub fn oper_get_oprid(
        &self,
        sp: &SearchPath,
        names: &[&str],
        left: Oid,
        right: Oid,
    ) -> Result<Option<Oid>> {
        let (schema, name) = self.deconstruct_qualified_name(names)?;
        if let Some(s) = schema {
            let nsp = self.lookup_explicit_namespace(sp, s, true)?;
            return Ok(nsp.and_then(|nsp| self.oper_by_key(name, left, right, nsp).map(|o| o.oid)));
        }
        Ok(sp
            .path
            .iter()
            .filter(|&&nsp| Some(nsp) != sp.temp)
            .find_map(|&nsp| self.oper_by_key(name, left, right, nsp))
            .map(|o| o.oid))
    }

    /// `OpernameGetCandidates`: visible operators named `names` of kind
    /// `kind` (`b'b'` infix, `b'l'` prefix; `None` = any). Each candidate's
    /// `args` is `[oprleft, oprright]`.
    pub fn oper_candidates(
        &self,
        sp: &SearchPath,
        names: &[&str],
        kind: Option<u8>,
        missing_schema_ok: bool,
    ) -> Result<(Vec<FuncCandidate>, u32)> {
        let mut flags = 0;
        let (schema, name) = self.deconstruct_qualified_name(names)?;
        let nsp = match schema {
            Some(s) => {
                flags |= fgc::SCHEMA_GIVEN;
                match self.lookup_explicit_namespace(sp, s, missing_schema_ok)? {
                    Some(n) => Some(n),
                    None => return Ok((Vec::new(), flags)),
                }
            }
            None => None,
        };
        if nsp.is_some() {
            flags |= fgc::SCHEMA_EXISTS;
        }
        let mut out: Vec<FuncCandidate> = Vec::new();
        for o in self.opers_named(name) {
            if kind.is_some_and(|k| k != o.oprkind) {
                continue;
            }
            flags |= fgc::NAME_EXISTS;
            let pathpos = match nsp {
                Some(nsp) if o.oprnamespace != nsp => continue,
                Some(_) => 0,
                None => {
                    let Some(pos) = sp
                        .path
                        .iter()
                        .position(|&s| s == o.oprnamespace && Some(s) != sp.temp)
                    else {
                        continue;
                    };
                    // Same operands as the previous one: keep the earlier
                    // namespace.
                    if let Some(prev) = out.last_mut()
                        && prev.args == [o.oprleft, o.oprright]
                    {
                        if pos < prev.pathpos {
                            prev.pathpos = pos;
                            prev.oid = o.oid;
                        }
                        continue;
                    }
                    pos
                }
            };
            flags |= fgc::NAME_VISIBLE;
            out.push(FuncCandidate {
                oid: o.oid,
                pathpos,
                nominalnargs: 2,
                args: vec![o.oprleft, o.oprright],
                nvargs: 0,
                ndargs: 0,
                argnumbers: None,
            });
        }
        out.reverse();
        Ok((out, flags))
    }
}

/// `MatchNamedCall`: does `p` have all of `argnames` (the last of `nargs`
/// call arguments), none of them also given positionally, and defaults
/// for the rest? Returns the parameter index of each call argument,
/// defaulted ones appended in order.
fn match_named_call(
    p: &crate::PgProc,
    nargs: usize,
    argnames: &[&str],
    opts: FuncOpts,
    pronargs: usize,
    flags: &mut u32,
) -> Option<Vec<usize>> {
    let names = p.proargnames.as_ref()?;
    let numpos = nargs - argnames.len();
    let mut argnumbers: Vec<usize> = (0..numpos).collect();
    let mut given = vec![false; names.len().max(pronargs)];
    given[..numpos].fill(true);
    let mut twice = false;
    for &name in argnames {
        let mut pp = 0;
        let mut found = false;
        for (i, n) in names.iter().enumerate() {
            // Input parameters only, unless OUT ones are included.
            if !opts.include_out_arguments
                && let Some(m) = &p.proargmodes
                && !matches!(m.get(i), Some(b'i' | b'b' | b'v'))
            {
                continue;
            }
            if n == name {
                twice |= given[pp];
                given[pp] = true;
                argnumbers.push(pp);
                found = true;
                break;
            }
            pp += 1;
        }
        if !found {
            return None;
        }
    }
    *flags |= fgc::ARGNAMES_MATCH;
    if twice {
        return None;
    }
    *flags |= fgc::ARGNAMES_NONDUP;
    let first_default = pronargs - p.pronargdefaults as usize;
    for (pp, &g) in given.iter().enumerate().take(pronargs).skip(numpos) {
        if g {
            continue;
        }
        if pp < first_default {
            return None;
        }
        argnumbers.push(pp);
    }
    *flags |= fgc::ARGNAMES_ALL;
    Some(argnumbers)
}
