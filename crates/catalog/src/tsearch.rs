//! Text search catalogs: `pg_ts_*` rows as the `types::tsearch` data the
//! executor needs (ts_cache.c), and the name lookups of namespace.c
//! (`get_ts_config_oid`, `TSConfigIsVisible`, ...).

use crate::{CatalogSnapshot, SearchPath};
use errors::Result;
use std::path::Path;
use storage::Oid;
use types::tsearch::config::{
    ConfigRow, DictRow, MapRow, TemplateRow, TsCache, TsCatalogData,
};

impl CatalogSnapshot {
    fn ts_nsp_name(&self, nsp: Oid) -> String {
        self.namespace(nsp).map(|n| n.nspname.clone()).unwrap_or_default()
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
        self.ts.get_or_init(|| {
            TsCache::new(self.ts_catalog_data(), tsearch_data.to_path_buf())
        })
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
        self.ts_config_name(oid).is_some_and(|(_, n)| {
            self.ts_config_oid_by_names(sp, &[n]).ok().flatten() == Some(oid)
        })
    }

    /// `TSDictionaryIsVisible`.
    pub fn ts_dict_is_visible(&self, sp: &SearchPath, oid: Oid) -> bool {
        self.ts_dict_name(oid).is_some_and(|(_, n)| {
            self.ts_dict_oid_by_names(sp, &[n]).ok().flatten() == Some(oid)
        })
    }
}
