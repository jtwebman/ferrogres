//! `CREATE CAST` and `CREATE AGGREGATE` rows: catalog/pg_cast.c
//! `CastCreate` and catalog/pg_aggregate.c `AggregateCreate`.

use crate::ddl::{PG_DEPEND, Writer, boolean, ch, int2, int4, oid, text};
use crate::opcmds::{o_, record_deps};
use crate::{CatalogSnapshot, DropPlan, PgAggregate, PgCast, PgTransform, ProcDef};
use errors::Result;
use storage::{Oid, Transaction};

const PG_TYPE: Oid = 1247;
const PG_PROC: Oid = 1255;
const PG_CAST: Oid = 2605;
pub const PG_TRANSFORM: Oid = 3576;
const PG_LANGUAGE: Oid = 2612;
const PG_OPERATOR: Oid = 2617;
const PG_AGGREGATE: Oid = 2600;

/// A resolved `CREATE AGGREGATE` (normal aggregates only).
#[derive(Clone, Debug)]
pub struct AggDef {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub argtypes: Vec<Oid>,
    pub rettype: Oid,
    pub parallel: u8,
    pub transfn: Oid,
    pub finalfn: Oid,
    pub combinefn: Oid,
    pub serialfn: Oid,
    pub deserialfn: Oid,
    pub finalextra: bool,
    pub finalmodify: u8,
    pub sortop: Oid,
    pub transtype: Oid,
    pub transspace: i32,
    pub initval: Option<String>,
    /// `n` normal, `o` ordered-set, `h` hypothetical-set.
    pub kind: u8,
    pub numdirectargs: i16,
    /// The VARIADIC parameter's type (0: none), the parameter modes and
    /// names (`None` when all IN / unnamed), as `ProcedureCreate` takes them.
    pub variadic: Oid,
    pub argmodes: Option<Vec<u8>>,
    pub argnames: Option<Vec<String>>,
    pub support: Oid,
    /// The moving-aggregate implementation (0 / `None`: none).
    pub mtransfn: Oid,
    pub minvtransfn: Oid,
    pub mfinalfn: Oid,
    pub mfinalextra: bool,
    pub mfinalmodify: u8,
    pub mtranstype: Oid,
    pub mtransspace: i32,
    pub minitval: Option<String>,
}

impl CatalogSnapshot {
    #[allow(clippy::too_many_arguments)]
    /// `CastCreate`; `incast`/`outcast` are the binary-coercion casts the
    /// function's argument and result go through (0: none).
    pub fn cast_create(
        &self,
        x: &Transaction,
        source: Oid,
        target: Oid,
        func: Oid,
        incast: Oid,
        outcast: Oid,
        context: u8,
        method: u8,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |o| self.rows.cast.iter().any(|c| c.oid == o))?;
        let row: PgCast = w.insert_row(vec![
            ("oid", oid(id)),
            ("castsource", oid(source)),
            ("casttarget", oid(target)),
            ("castfunc", oid(func)),
            ("castcontext", ch(context)),
            ("castmethod", ch(method)),
        ])?;
        let mut refs = vec![(PG_TYPE, source), (PG_TYPE, target)];
        if func != 0 {
            refs.push((PG_PROC, func));
        }
        if incast != 0 {
            refs.push((PG_CAST, incast));
        }
        if outcast != 0 {
            refs.push((PG_CAST, outcast));
        }
        record_deps(&w, PG_CAST, id, refs, b'n')?;
        let mut rows = self.rows.clone();
        rows.cast.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `CreateTransform`'s row and dependencies; `replace`: the OID of the
    /// transform being replaced (its functions change, its dependencies
    /// are rebuilt).
    pub fn transform_create(
        &self,
        x: &Transaction,
        typ: Oid,
        lang: Oid,
        fromsql: Oid,
        tosql: Oid,
        replace: Option<Oid>,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let mut rows = self.rows.clone();
        let id = match replace {
            Some(id) => {
                let vals = vec![("trffromsql", oid(fromsql)), ("trftosql", oid(tosql))];
                let new: PgTransform = self.update_catalog_row(x, PG_TRANSFORM, id, &vals)?;
                rows.transform.retain(|t| t.oid != id);
                rows.transform.push(new);
                // deleteDependencyRecordsFor(..., skipExtensionDeps = true)
                self.delete_where(x, PG_DEPEND, 7, |v| {
                    o_(v, 0) == PG_TRANSFORM
                        && o_(v, 1) == id
                        && v[6].as_ref().map(|d| d.as_char()) != Some(b'e')
                })?;
                id
            }
            None => {
                let id = self.new_oid(x, |o| self.transform(o).is_some())?;
                let row: PgTransform = (Writer { snap: self, x }).insert_row(vec![
                    ("oid", oid(id)),
                    ("trftype", oid(typ)),
                    ("trflang", oid(lang)),
                    ("trffromsql", oid(fromsql)),
                    ("trftosql", oid(tosql)),
                ])?;
                rows.transform.push(row);
                id
            }
        };
        let mut refs = vec![(PG_LANGUAGE, lang), (PG_TYPE, typ)];
        for f in [fromsql, tosql] {
            if f != 0 {
                refs.push((PG_PROC, f));
            }
        }
        record_deps(&Writer { snap: self, x }, PG_TRANSFORM, id, refs, b'n')?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// The pg_transform part of `performDeletion`.
    pub(crate) fn drop_transform_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids: Vec<Oid> = (plan.objects.iter())
            .filter(|p| p.0.0 == PG_TRANSFORM && p.0.2 == 0)
            .map(|p| p.0.1)
            .collect();
        let mut rows = self.rows.clone();
        if !ids.is_empty() {
            self.delete_where(x, PG_TRANSFORM, 1, |v| ids.contains(&o_(v, 0)))?;
            rows.transform.retain(|t| !ids.contains(&t.oid));
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `AggregateCreate`: the pg_proc row and the pg_aggregate row, with
    /// their dependencies; `replace`: CREATE OR REPLACE of that aggregate
    /// (checked by the caller).
    pub fn aggregate_create(
        &self,
        x: &Transaction,
        a: &AggDef,
        replace: Option<Oid>,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let d = ProcDef {
            name: a.name.clone(),
            namespace: a.namespace,
            owner: a.owner,
            lang: 12,
            cost: 1.0,
            rows: 0.0,
            variadic: a.variadic,
            support: a.support,
            kind: b'a',
            secdef: false,
            leakproof: false,
            strict: false,
            retset: false,
            volatile: b'i',
            parallel: a.parallel,
            rettype: a.rettype,
            argtypes: a.argtypes.clone(),
            allargtypes: a.argmodes.as_ref().map(|_| a.argtypes.clone()),
            argmodes: a.argmodes.clone(),
            argnames: a.argnames.clone(),
            ndefaults: 0,
            argdefaults: None,
            trftypes: None,
            prosrc: "aggregate_dummy".into(),
            probin: None,
            sqlbody: None,
            config: None,
            expr_deps: Vec::new(),
        };
        let (procoid, snap) = match replace {
            Some(p) => {
                let snap = self.replace_proc(x, p, &d)?;
                snap.delete_where(x, PG_AGGREGATE, 1, |v| crate::opcmds::o_(v, 0) == p)?;
                (p, snap)
            }
            None => self.create_proc(x, &d)?,
        };
        let w = Writer { snap: &snap, x };
        let row: PgAggregate = w.insert_row(vec![
            ("aggfnoid", oid(procoid)),
            ("aggkind", ch(a.kind)),
            ("aggnumdirectargs", int2(a.numdirectargs)),
            ("aggtransfn", oid(a.transfn)),
            ("aggfinalfn", oid(a.finalfn)),
            ("aggcombinefn", oid(a.combinefn)),
            ("aggserialfn", oid(a.serialfn)),
            ("aggdeserialfn", oid(a.deserialfn)),
            ("aggmtransfn", oid(a.mtransfn)),
            ("aggminvtransfn", oid(a.minvtransfn)),
            ("aggmfinalfn", oid(a.mfinalfn)),
            ("aggfinalextra", boolean(a.finalextra)),
            ("aggmfinalextra", boolean(a.mfinalextra)),
            ("aggfinalmodify", ch(a.finalmodify)),
            ("aggmfinalmodify", ch(a.mfinalmodify)),
            ("aggsortop", oid(a.sortop)),
            ("aggtranstype", oid(a.transtype)),
            ("aggtransspace", int4(a.transspace)),
            ("aggmtranstype", oid(a.mtranstype)),
            ("aggmtransspace", int4(a.mtransspace)),
            ("agginitval", a.initval.as_deref().and_then(text)),
            ("aggminitval", a.minitval.as_deref().and_then(text)),
        ])?;
        let mut refs = Vec::new();
        for f in [
            a.transfn,
            a.finalfn,
            a.combinefn,
            a.serialfn,
            a.deserialfn,
            a.mtransfn,
            a.minvtransfn,
            a.mfinalfn,
        ] {
            if f != 0 {
                refs.push((PG_PROC, f));
            }
        }
        if a.sortop != 0 {
            refs.push((PG_OPERATOR, a.sortop));
        }
        record_deps(&w, PG_PROC, procoid, refs, b'n')?;
        let mut rows = snap.rows.clone();
        rows.aggregate.retain(|r| r.aggfnoid != procoid);
        rows.aggregate.push(row);
        Ok((procoid, CatalogSnapshot::new(self.db, rows)))
    }
}
