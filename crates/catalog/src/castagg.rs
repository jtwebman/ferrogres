//! `CREATE CAST` and `CREATE AGGREGATE` rows: catalog/pg_cast.c
//! `CastCreate` and catalog/pg_aggregate.c `AggregateCreate`.

use crate::ddl::{Writer, boolean, ch, int2, int4, oid, text};
use crate::opcmds::record_deps;
use crate::{CatalogSnapshot, PgAggregate, PgCast, ProcDef};
use errors::Result;
use storage::{Oid, Transaction};

const PG_TYPE: Oid = 1247;
const PG_PROC: Oid = 1255;
const PG_CAST: Oid = 2605;
const PG_OPERATOR: Oid = 2617;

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

    /// `AggregateCreate` for a normal aggregate: the pg_proc row and the
    /// pg_aggregate row, with their dependencies.
    pub fn aggregate_create(
        &self,
        x: &Transaction,
        a: &AggDef,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let d = ProcDef {
            name: a.name.clone(),
            namespace: a.namespace,
            owner: a.owner,
            lang: 12,
            cost: 1.0,
            rows: 0.0,
            variadic: 0,
            support: 0,
            kind: b'a',
            secdef: false,
            leakproof: false,
            strict: false,
            retset: false,
            volatile: b'i',
            parallel: a.parallel,
            rettype: a.rettype,
            argtypes: a.argtypes.clone(),
            allargtypes: None,
            argmodes: None,
            argnames: None,
            ndefaults: 0,
            argdefaults: None,
            prosrc: "aggregate_dummy".into(),
            probin: None,
            sqlbody: None,
            config: None,
            expr_deps: Vec::new(),
        };
        let (procoid, snap) = self.create_proc(x, &d)?;
        let w = Writer { snap: &snap, x };
        let row: PgAggregate = w.insert_row(vec![
            ("aggfnoid", oid(procoid)),
            ("aggkind", ch(b'n')),
            ("aggnumdirectargs", int2(0)),
            ("aggtransfn", oid(a.transfn)),
            ("aggfinalfn", oid(a.finalfn)),
            ("aggcombinefn", oid(a.combinefn)),
            ("aggserialfn", oid(a.serialfn)),
            ("aggdeserialfn", oid(a.deserialfn)),
            ("aggmtransfn", oid(0)),
            ("aggminvtransfn", oid(0)),
            ("aggmfinalfn", oid(0)),
            ("aggfinalextra", boolean(a.finalextra)),
            ("aggmfinalextra", boolean(false)),
            ("aggfinalmodify", ch(a.finalmodify)),
            ("aggmfinalmodify", ch(b'r')),
            ("aggsortop", oid(a.sortop)),
            ("aggtranstype", oid(a.transtype)),
            ("aggtransspace", int4(a.transspace)),
            ("aggmtranstype", oid(0)),
            ("aggmtransspace", int4(0)),
            ("agginitval", a.initval.as_deref().and_then(text)),
            ("aggminitval", None),
        ])?;
        let mut refs = Vec::new();
        for f in [a.transfn, a.finalfn, a.combinefn, a.serialfn, a.deserialfn] {
            if f != 0 {
                refs.push((PG_PROC, f));
            }
        }
        if a.sortop != 0 {
            refs.push((PG_OPERATOR, a.sortop));
        }
        record_deps(&w, PG_PROC, procoid, refs, b'n')?;
        let mut rows = snap.rows.clone();
        rows.aggregate.push(row);
        Ok((procoid, CatalogSnapshot::new(self.db, rows)))
    }
}
