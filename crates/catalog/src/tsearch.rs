//! Text search catalogs: `pg_ts_*` rows as the `types::tsearch` data the
//! executor needs (ts_cache.c), and the name lookups of namespace.c
//! (`get_ts_config_oid`, `TSConfigIsVisible`, ...).

use crate::ddl::{PG_DEPEND, PG_NAMESPACE, PG_SHDEPEND, Vals, Writer, int4, name, oid, text};
use crate::opcmds::{o_, owner_dep, record_deps, replace};
use crate::{
    CatalogSnapshot, DropPlan, PgTsConfig, PgTsConfigMap, PgTsDict, PgTsParser, PgTsTemplate,
    SearchPath,
};
use errors::{Result, error, sqlstate};
use std::path::Path;
use storage::{Oid, Transaction};

pub const PG_TS_DICT: Oid = 3600;
pub const PG_TS_PARSER: Oid = 3601;
pub const PG_TS_CONFIG: Oid = 3602;
pub const PG_TS_CONFIG_MAP: Oid = 3603;
pub const PG_TS_TEMPLATE: Oid = 3764;
const PG_PROC: Oid = 1255;
use types::tsearch::config::{ConfigRow, DictRow, MapRow, TemplateRow, TsCache, TsCatalogData};

impl CatalogSnapshot {
    fn ts_nsp_name(&self, nsp: Oid) -> String {
        self.namespace(nsp)
            .map(|n| n.nspname.clone())
            .unwrap_or_default()
    }

    /// An extension's text search template init function: the C function
    /// `proc` (`pg_ts_template.tmplinit`) when its library provides it.
    pub fn ts_ext_init(&self, proc: Oid) -> Option<types::tsearch::dict::ExtInit> {
        let p = self.proc(proc)?;
        let db = self.ext_database();
        let f: types::tsearch::dict::ExtInitFn =
            match ext::lookup(contrib::LIBRARIES, db, p.probin.as_deref()?, &p.prosrc)? {
                ext::Function::Old(ext::old::Function::TsInit(f)) => std::sync::Arc::new(f),
                ext::Function::TsInit(f) => ext::host::ts_init(f),
                _ => return None,
            };
        Some(types::tsearch::dict::ExtInit(f))
    }

    /// The `pg_ts_*` rows as plain data.
    fn ts_catalog_data(&self) -> TsCatalogData {
        let r = &self.rows;
        let prosrc = |oid: Oid| self.proc(oid).map(|p| p.prosrc.clone());
        TsCatalogData {
            templates: r
                .ts_template
                .iter()
                .map(|t| TemplateRow {
                    oid: t.oid,
                    name: t.tmplname.clone(),
                    schema: self.ts_nsp_name(t.tmplnamespace),
                    init: prosrc(t.tmplinit),
                    ext_init: self.ts_ext_init(t.tmplinit),
                    lexize: prosrc(t.tmpllexize).unwrap_or_default(),
                })
                .collect(),
            dicts: r
                .ts_dict
                .iter()
                .map(|d| DictRow {
                    oid: d.oid,
                    name: d.dictname.clone(),
                    schema: self.ts_nsp_name(d.dictnamespace),
                    template: d.dicttemplate,
                    options: d.dictinitoption.clone(),
                })
                .collect(),
            configs: r
                .ts_config
                .iter()
                .map(|c| ConfigRow {
                    oid: c.oid,
                    name: c.cfgname.clone(),
                    schema: self.ts_nsp_name(c.cfgnamespace),
                    parser: c.cfgparser,
                })
                .collect(),
            maps: r
                .ts_config_map
                .iter()
                .map(|m| MapRow {
                    cfg: m.mapcfg,
                    tokentype: m.maptokentype,
                    seqno: m.mapseqno,
                    dict: m.mapdict,
                })
                .collect(),
        }
    }

    /// The text search caches (initialized dictionaries, resolved
    /// configurations) of this snapshot: shared by every session using it,
    /// so a new snapshot (after DDL) starts with empty ones. `tsearch_data`
    /// is only used by the first call.
    pub fn ts_cache(&self, tsearch_data: &Path) -> &TsCache {
        self.ts
            .get_or_init(|| TsCache::new(self.ts_catalog_data(), tsearch_data.to_path_buf()))
    }

    /// `get_ts_config_oid` / `get_ts_dict_oid` with `missing_ok`: `names`
    /// is `[schema.]name`; `find(name, namespace)` is the row lookup.
    fn ts_lookup(
        &self,
        sp: &SearchPath,
        names: &[&str],
        find: impl Fn(&str, Oid) -> Option<Oid>,
    ) -> Result<Option<Oid>> {
        let (schema, name) = self.deconstruct_qualified_name(names)?;
        Ok(match schema {
            Some(s) => self
                .lookup_explicit_namespace(sp, s, true)?
                .and_then(|n| find(name, n)),
            None => sp.path.iter().find_map(|&n| find(name, n)),
        })
    }

    pub fn ts_config_oid_by_names(&self, sp: &SearchPath, names: &[&str]) -> Result<Option<Oid>> {
        self.ts_lookup(sp, names, |n, nsp| {
            self.rows
                .ts_config
                .iter()
                .find(|c| c.cfgname == n && c.cfgnamespace == nsp)
                .map(|c| c.oid)
        })
    }

    pub fn ts_dict_oid_by_names(&self, sp: &SearchPath, names: &[&str]) -> Result<Option<Oid>> {
        self.ts_lookup(sp, names, |n, nsp| {
            self.rows
                .ts_dict
                .iter()
                .find(|c| c.dictname == n && c.dictnamespace == nsp)
                .map(|c| c.oid)
        })
    }

    /// `(namespace, name)` of a configuration.
    pub fn ts_config_name(&self, oid: Oid) -> Option<(Oid, &str)> {
        let c = self.rows.ts_config.iter().find(|c| c.oid == oid)?;
        Some((c.cfgnamespace, &c.cfgname))
    }

    /// `(namespace, name)` of a dictionary.
    pub fn ts_dict_name(&self, oid: Oid) -> Option<(Oid, &str)> {
        let c = self.rows.ts_dict.iter().find(|c| c.oid == oid)?;
        Some((c.dictnamespace, &c.dictname))
    }

    /// `TSConfigIsVisible`.
    pub fn ts_config_is_visible(&self, sp: &SearchPath, oid: Oid) -> bool {
        self.ts_config_name(oid)
            .is_some_and(|(_, n)| self.ts_config_oid_by_names(sp, &[n]).ok().flatten() == Some(oid))
    }

    /// `TSDictionaryIsVisible`.
    pub fn ts_dict_is_visible(&self, sp: &SearchPath, oid: Oid) -> bool {
        self.ts_dict_name(oid)
            .is_some_and(|(_, n)| self.ts_dict_oid_by_names(sp, &[n]).ok().flatten() == Some(oid))
    }
}

// --- DDL: tsearchcmds.c row writing, alter.c rename/owner/schema, deletion ---

fn cfg_failed(what: &str, id: Oid) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "cache lookup failed for text search %s %u", what, id
    )
}

impl CatalogSnapshot {
    pub fn ts_template_oid_by_names(&self, sp: &SearchPath, names: &[&str]) -> Result<Option<Oid>> {
        self.ts_lookup(sp, names, |n, nsp| {
            self.rows
                .ts_template
                .iter()
                .find(|c| c.tmplname == n && c.tmplnamespace == nsp)
                .map(|c| c.oid)
        })
    }

    pub fn ts_parser_oid_by_names(&self, sp: &SearchPath, names: &[&str]) -> Result<Option<Oid>> {
        self.ts_lookup(sp, names, |n, nsp| {
            self.rows
                .ts_parser
                .iter()
                .find(|c| c.prsname == n && c.prsnamespace == nsp)
                .map(|c| c.oid)
        })
    }

    /// `(namespace, name)` of a template.
    pub fn ts_template_name(&self, oid: Oid) -> Option<(Oid, &str)> {
        let c = self.rows.ts_template.iter().find(|c| c.oid == oid)?;
        Some((c.tmplnamespace, &c.tmplname))
    }

    /// `(namespace, name)` of a parser.
    pub fn ts_parser_name(&self, oid: Oid) -> Option<(Oid, &str)> {
        let c = self.rows.ts_parser.iter().find(|c| c.oid == oid)?;
        Some((c.prsnamespace, &c.prsname))
    }

    pub fn ts_dict_by_oid(&self, oid: Oid) -> Option<&PgTsDict> {
        self.rows.ts_dict.iter().find(|c| c.oid == oid)
    }

    pub fn ts_config_by_oid(&self, oid: Oid) -> Option<&PgTsConfig> {
        self.rows.ts_config.iter().find(|c| c.oid == oid)
    }

    pub fn ts_template_by_oid(&self, oid: Oid) -> Option<&PgTsTemplate> {
        self.rows.ts_template.iter().find(|c| c.oid == oid)
    }

    /// The `(token type, seqno, dictionary)` map rows of a configuration.
    pub fn ts_config_maps(&self, cfg: Oid) -> Vec<(i32, i32, Oid)> {
        self.rows
            .ts_config_map
            .iter()
            .filter(|m| m.mapcfg == cfg)
            .map(|m| (m.maptokentype, m.mapseqno, m.mapdict))
            .collect()
    }

    /// `DefineTSDictionary`'s insert and `makeDictionaryDependencies`.
    pub fn ts_dict_insert(
        &self,
        x: &Transaction,
        dictname: &str,
        ns: Oid,
        owner: Oid,
        template: Oid,
        options: Option<&str>,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.ts_dict_by_oid(i).is_some())?;
        let row: PgTsDict = w.insert_row(vec![
            ("oid", oid(id)),
            ("dictname", name(dictname)),
            ("dictnamespace", oid(ns)),
            ("dictowner", oid(owner)),
            ("dicttemplate", oid(template)),
            ("dictinitoption", options.and_then(text)),
        ])?;
        owner_dep(&w, PG_TS_DICT, id, owner)?;
        record_deps(
            &w,
            PG_TS_DICT,
            id,
            vec![(PG_NAMESPACE, ns), (PG_TS_TEMPLATE, template)],
            b'n',
        )?;
        let mut rows = self.rows.clone();
        rows.ts_dict.push(row);
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterTSDictionary`'s update of `dictinitoption`.
    pub fn ts_dict_set_options(
        &self,
        x: &Transaction,
        id: Oid,
        options: Option<&str>,
    ) -> Result<CatalogSnapshot> {
        let row: PgTsDict = self.update_catalog_row(
            x,
            PG_TS_DICT,
            id,
            &vec![("dictinitoption", options.and_then(text))],
        )?;
        let mut rows = self.rows.clone();
        replace(&mut rows.ts_dict, |r| r.oid == id, row);
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `DefineTSTemplate`'s insert and dependencies.
    pub fn ts_template_insert(
        &self,
        x: &Transaction,
        tmplname: &str,
        ns: Oid,
        init: Oid,
        lexize: Oid,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.ts_template_by_oid(i).is_some())?;
        let row: PgTsTemplate = w.insert_row(vec![
            ("oid", oid(id)),
            ("tmplname", name(tmplname)),
            ("tmplnamespace", oid(ns)),
            ("tmplinit", oid(init)),
            ("tmpllexize", oid(lexize)),
        ])?;
        let mut refs = vec![(PG_NAMESPACE, ns), (PG_PROC, lexize)];
        if init != 0 {
            refs.push((PG_PROC, init));
        }
        record_deps(&w, PG_TS_TEMPLATE, id, refs, b'n')?;
        let mut rows = self.rows.clone();
        rows.ts_template.push(row);
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `DefineTSParser`'s insert and dependencies; `funcs` is start,
    /// gettoken, end, headline (0: none), lextypes.
    pub fn ts_parser_insert(
        &self,
        x: &Transaction,
        prsname: &str,
        ns: Oid,
        funcs: [Oid; 5],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.rows.ts_parser.iter().any(|p| p.oid == i))?;
        let row: PgTsParser = w.insert_row(vec![
            ("oid", oid(id)),
            ("prsname", name(prsname)),
            ("prsnamespace", oid(ns)),
            ("prsstart", oid(funcs[0])),
            ("prstoken", oid(funcs[1])),
            ("prsend", oid(funcs[2])),
            ("prsheadline", oid(funcs[3])),
            ("prslextype", oid(funcs[4])),
        ])?;
        let mut refs = vec![(PG_NAMESPACE, ns)];
        refs.extend(funcs.iter().filter(|&&f| f != 0).map(|&f| (PG_PROC, f)));
        record_deps(&w, PG_TS_PARSER, id, refs, b'n')?;
        let mut rows = self.rows.clone();
        rows.ts_parser.push(row);
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `makeConfigurationDependencies` (the owner and the namespace,
    /// parser and mapped dictionaries); with `remove_old` the old rows go
    /// first (except extension membership). `self` has the new map.
    fn ts_config_deps(&self, x: &Transaction, cfg: &PgTsConfig, remove_old: bool) -> Result<()> {
        if remove_old {
            self.delete_where(x, PG_DEPEND, 7, |v| {
                o_(v, 0) == PG_TS_CONFIG
                    && o_(v, 1) == cfg.oid
                    && v[6].as_ref().map(|d| d.as_char()) != Some(b'e')
            })?;
            self.delete_where(x, PG_SHDEPEND, 3, |v| {
                o_(v, 0) == self.db.oid && o_(v, 1) == PG_TS_CONFIG && o_(v, 2) == cfg.oid
            })?;
        }
        let w = Writer { snap: self, x };
        owner_dep(&w, PG_TS_CONFIG, cfg.oid, cfg.cfgowner)?;
        let mut refs = vec![
            (PG_NAMESPACE, cfg.cfgnamespace),
            (PG_TS_PARSER, cfg.cfgparser),
        ];
        for m in self.ts_config_maps(cfg.oid) {
            refs.push((PG_TS_DICT, m.2));
        }
        record_deps(&w, PG_TS_CONFIG, cfg.oid, refs, b'n')
    }

    fn insert_map_row(
        &self,
        x: &Transaction,
        cfg: Oid,
        tok: i32,
        seq: i32,
        dict: Oid,
    ) -> Result<PgTsConfigMap> {
        Writer { snap: self, x }.insert_row(vec![
            ("mapcfg", oid(cfg)),
            ("maptokentype", int4(tok)),
            ("mapseqno", int4(seq)),
            ("mapdict", oid(dict)),
        ])
    }

    /// `DefineTSConfiguration`: the row, a copy of `source`'s map, and the
    /// dependencies.
    pub fn ts_config_insert(
        &self,
        x: &Transaction,
        cfgname: &str,
        ns: Oid,
        owner: Oid,
        parser: Oid,
        source: Option<Oid>,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.ts_config_by_oid(i).is_some())?;
        let row: PgTsConfig = w.insert_row(vec![
            ("oid", oid(id)),
            ("cfgname", name(cfgname)),
            ("cfgnamespace", oid(ns)),
            ("cfgowner", oid(owner)),
            ("cfgparser", oid(parser)),
        ])?;
        let mut rows = self.rows.clone();
        rows.ts_config.push(row.clone());
        if let Some(src) = source {
            for (tok, seq, dict) in self.ts_config_maps(src) {
                rows.ts_config_map
                    .push(self.insert_map_row(x, id, tok, seq, dict)?);
            }
        }
        x.command_counter_increment()?;
        let snap = CatalogSnapshot::new(self.db, rows);
        snap.ts_config_deps(x, &row, false)?;
        Ok((id, snap))
    }

    /// ALTER TEXT SEARCH CONFIGURATION: replace the whole map of `cfg`
    /// with `maps` and redo the dependencies.
    pub fn ts_config_set_map(
        &self,
        x: &Transaction,
        cfg: Oid,
        maps: &[(i32, i32, Oid)],
    ) -> Result<CatalogSnapshot> {
        self.delete_where(x, PG_TS_CONFIG_MAP, 1, |v| o_(v, 0) == cfg)?;
        let mut rows = self.rows.clone();
        rows.ts_config_map.retain(|m| m.mapcfg != cfg);
        for &(tok, seq, dict) in maps {
            rows.ts_config_map
                .push(self.insert_map_row(x, cfg, tok, seq, dict)?);
        }
        x.command_counter_increment()?;
        let snap = CatalogSnapshot::new(self.db, rows);
        let row = snap
            .ts_config_by_oid(cfg)
            .ok_or_else(|| cfg_failed("configuration", cfg))?
            .clone();
        snap.ts_config_deps(x, &row, true)?;
        x.command_counter_increment()?;
        Ok(snap)
    }

    /// ALTER ... RENAME / OWNER TO / SET SCHEMA of a text search object:
    /// set these columns and move the dependencies that follow.
    pub fn alter_ts_object(
        &self,
        x: &Transaction,
        class: Oid,
        objid: Oid,
        vals: &Vals,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let (old_nsp, old_owner, new_nsp, new_owner);
        match class {
            PG_TS_DICT => {
                let old = self
                    .ts_dict_by_oid(objid)
                    .ok_or_else(|| cfg_failed("dictionary", objid))?;
                (old_nsp, old_owner) = (old.dictnamespace, old.dictowner);
                let r: PgTsDict = self.update_catalog_row(x, class, objid, vals)?;
                (new_nsp, new_owner) = (r.dictnamespace, r.dictowner);
                replace(&mut rows.ts_dict, |o| o.oid == objid, r);
            }
            PG_TS_CONFIG => {
                let old = self
                    .ts_config_by_oid(objid)
                    .ok_or_else(|| cfg_failed("configuration", objid))?;
                (old_nsp, old_owner) = (old.cfgnamespace, old.cfgowner);
                let r: PgTsConfig = self.update_catalog_row(x, class, objid, vals)?;
                (new_nsp, new_owner) = (r.cfgnamespace, r.cfgowner);
                replace(&mut rows.ts_config, |o| o.oid == objid, r);
            }
            PG_TS_TEMPLATE => {
                let old = self
                    .ts_template_by_oid(objid)
                    .ok_or_else(|| cfg_failed("template", objid))?;
                old_nsp = old.tmplnamespace;
                let r: PgTsTemplate = self.update_catalog_row(x, class, objid, vals)?;
                (new_nsp, old_owner, new_owner) = (r.tmplnamespace, 0, 0);
                replace(&mut rows.ts_template, |o| o.oid == objid, r);
            }
            _ => {
                let old = self
                    .rows
                    .ts_parser
                    .iter()
                    .find(|p| p.oid == objid)
                    .ok_or_else(|| cfg_failed("parser", objid))?;
                old_nsp = old.prsnamespace;
                let r: PgTsParser = self.update_catalog_row(x, class, objid, vals)?;
                (new_nsp, old_owner, new_owner) = (r.prsnamespace, 0, 0);
                replace(&mut rows.ts_parser, |o| o.oid == objid, r);
            }
        }
        let w = Writer { snap: self, x };
        if new_nsp != old_nsp {
            self.delete_where(x, PG_DEPEND, 6, |v| {
                o_(v, 0) == class
                    && o_(v, 1) == objid
                    && o_(v, 3) == PG_NAMESPACE
                    && o_(v, 4) == old_nsp
            })?;
            w.depend((class, objid, 0), (PG_NAMESPACE, new_nsp, 0), b'n')?;
        }
        if new_owner != old_owner {
            self.delete_where(x, PG_SHDEPEND, 7, |v| {
                o_(v, 0) == self.db.oid
                    && o_(v, 1) == class
                    && o_(v, 2) == objid
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
            })?;
            owner_dep(&w, class, objid, new_owner)?;
        }
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The text search part of `performDeletion`: the rows of dropped
    /// dictionaries, configurations (with their maps), templates and
    /// parsers.
    pub(crate) fn drop_ts_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids = |class: Oid| -> Vec<Oid> {
            plan.objects
                .iter()
                .filter(|p| p.0.0 == class && p.0.2 == 0)
                .map(|p| p.0.1)
                .collect()
        };
        let (dicts, cfgs, tmpls, prss) = (
            ids(PG_TS_DICT),
            ids(PG_TS_CONFIG),
            ids(PG_TS_TEMPLATE),
            ids(PG_TS_PARSER),
        );
        if dicts.is_empty() && cfgs.is_empty() && tmpls.is_empty() && prss.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        self.delete_where(x, PG_TS_DICT, 1, |v| dicts.contains(&o_(v, 0)))?;
        self.delete_where(x, PG_TS_CONFIG, 1, |v| cfgs.contains(&o_(v, 0)))?;
        self.delete_where(x, PG_TS_CONFIG_MAP, 1, |v| cfgs.contains(&o_(v, 0)))?;
        self.delete_where(x, PG_TS_TEMPLATE, 1, |v| tmpls.contains(&o_(v, 0)))?;
        self.delete_where(x, PG_TS_PARSER, 1, |v| prss.contains(&o_(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.ts_dict.retain(|r| !dicts.contains(&r.oid));
        rows.ts_config.retain(|r| !cfgs.contains(&r.oid));
        rows.ts_config_map.retain(|r| !cfgs.contains(&r.mapcfg));
        rows.ts_template.retain(|r| !tmpls.contains(&r.oid));
        rows.ts_parser.retain(|r| !prss.contains(&r.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
