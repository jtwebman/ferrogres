//! The catalog side of CREATE/ALTER/DROP FUNCTION and PROCEDURE: the
//! pg_proc row (src/backend/catalog/pg_proc.c `ProcedureCreate`), its
//! pg_depend and pg_shdepend rows, updates for CREATE OR REPLACE and ALTER
//! (functioncmds.c `AlterFunction`, alter.c, pg_shdepend.c
//! `changeDependencyOnOwner`), and deletion (`RemoveFunctionById` plus
//! dependency.c's cleanup). Validation is the query crate's job; rows are
//! written as given. Like `ddl`, no catalog index entries are written.

use crate::ddl::{Vals, Writer, boolean, ch, int2, int4, name, oid, text};
use crate::rows::make_array;
use crate::{CatalogSnapshot, PgLanguage, PgProc, Row};
use errors::{Result, error, sqlstate};
use std::collections::HashMap;
use storage::{Cluster, Oid, Transaction};
use types::Datum;

pub const C_LANGUAGE_ID: Oid = 13;
pub const SQL_LANGUAGE_ID: Oid = 14;

const PG_PROC: Oid = 1255;
const PG_TYPE: Oid = 1247;
const PG_AUTHID: Oid = 1260;
const PG_SHDEPEND: Oid = 1214;
const PG_NAMESPACE: Oid = 2615;
const PG_LANGUAGE: Oid = 2612;
const PG_DEPEND: Oid = 2608;
const PG_DESCRIPTION: Oid = 2609;
const PG_AGGREGATE: Oid = 2600;
const BOOTSTRAP_SUPERUSERID: Oid = 10;

/// One pg_proc row as ProcedureCreate gets it (types resolved, defaults
/// and SQL body already `nodeToString` text).
#[derive(Clone, Debug, PartialEq)]
pub struct ProcDef {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub lang: Oid,
    pub cost: f32,
    pub rows: f32,
    pub variadic: Oid,
    pub support: Oid,
    /// `f`, `p`, `a`, `w`.
    pub kind: u8,
    pub secdef: bool,
    pub leakproof: bool,
    pub strict: bool,
    pub retset: bool,
    pub volatile: u8,
    pub parallel: u8,
    pub rettype: Oid,
    pub argtypes: Vec<Oid>,
    pub allargtypes: Option<Vec<Oid>>,
    pub argmodes: Option<Vec<u8>>,
    pub argnames: Option<Vec<String>>,
    pub ndefaults: i16,
    pub argdefaults: Option<String>,
    /// `protrftypes`: the types whose transforms the function uses.
    pub trftypes: Option<Vec<Oid>>,
    pub prosrc: String,
    pub probin: Option<String>,
    pub sqlbody: Option<String>,
    pub config: Option<Vec<String>>,
    /// What the defaults and SQL body use, `(classid, objid, objsubid)`.
    pub expr_deps: Vec<(Oid, Oid, i32)>,
}

/// catalog.c `IsPinnedObject` (as in `ddl`).
fn is_pinned(class: Oid, obj: Oid) -> bool {
    const PG_DATABASE: Oid = 1262;
    obj < 12000 && class != PG_DATABASE && !(class == PG_NAMESPACE && obj == 2200)
}

fn text_array(v: &[String]) -> Datum {
    let e: Vec<Datum> = v.iter().map(|s| Datum::from_bytes(s.as_bytes())).collect();
    make_array(25, 1, &e, -1, b'i')
}

/// The pg_proc values of `d` (all but `oid`, `proowner`, `proacl`).
fn proc_vals(d: &ProcDef) -> Vals {
    let oidv = |v: &[Oid]| {
        make_array(
            26,
            0,
            &v.iter().map(|&o| Datum::from_oid(o)).collect::<Vec<_>>(),
            4,
            b'i',
        )
    };
    let oida = |v: &[Oid]| {
        make_array(
            26,
            1,
            &v.iter().map(|&o| Datum::from_oid(o)).collect::<Vec<_>>(),
            4,
            b'i',
        )
    };
    let chara = |v: &[u8]| {
        make_array(
            18,
            1,
            &v.iter().map(|&c| Datum::from_char(c)).collect::<Vec<_>>(),
            1,
            b'c',
        )
    };
    vec![
        ("proname", name(&d.name)),
        ("pronamespace", oid(d.namespace)),
        ("prolang", oid(d.lang)),
        ("procost", Some(Datum::from_f32(d.cost))),
        ("prorows", Some(Datum::from_f32(d.rows))),
        ("provariadic", oid(d.variadic)),
        ("prosupport", oid(d.support)),
        ("prokind", ch(d.kind)),
        ("prosecdef", boolean(d.secdef)),
        ("proleakproof", boolean(d.leakproof)),
        ("proisstrict", boolean(d.strict)),
        ("proretset", boolean(d.retset)),
        ("provolatile", ch(d.volatile)),
        ("proparallel", ch(d.parallel)),
        ("pronargs", int2(d.argtypes.len() as i16)),
        ("pronargdefaults", int2(d.ndefaults)),
        ("prorettype", oid(d.rettype)),
        ("proargtypes", Some(oidv(&d.argtypes))),
        ("proallargtypes", d.allargtypes.as_deref().map(oida)),
        ("proargmodes", d.argmodes.as_deref().map(chara)),
        ("proargnames", d.argnames.as_deref().map(text_array)),
        ("proargdefaults", d.argdefaults.as_deref().and_then(text)),
        ("protrftypes", d.trftypes.as_deref().map(oida)),
        ("prosrc", text(&d.prosrc)),
        ("probin", d.probin.as_deref().and_then(text)),
        ("prosqlbody", d.sqlbody.as_deref().and_then(text)),
        ("proconfig", d.config.as_deref().map(text_array)),
    ]
}

/// The objects a function depends on normally (ProcedureCreate), sorted
/// and without duplicates (`eliminate_duplicate_dependencies`).
fn proc_deps(d: &ProcDef) -> Vec<(Oid, Oid, i32)> {
    let mut v = vec![
        (PG_NAMESPACE, d.namespace, 0),
        (PG_LANGUAGE, d.lang, 0),
        (PG_TYPE, d.rettype, 0),
    ];
    for &t in d.allargtypes.as_ref().unwrap_or(&d.argtypes) {
        v.push((PG_TYPE, t, 0));
    }
    if d.support != 0 {
        v.push((PG_PROC, d.support, 0));
    }
    v.extend(&d.expr_deps);
    // Sub-ids compare unsigned, so the whole object sorts first.
    v.sort_unstable_by_key(|&(c, o, s)| (c, o, s as u32));
    let mut out: Vec<(Oid, Oid, i32)> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(p) if (p.0, p.1) == (r.0, r.1) && p.2 == r.2 => {}
            // A column reference stands in for the whole table.
            Some(p) if (p.0, p.1) == (r.0, r.1) && p.2 == 0 => p.2 = r.2,
            _ => out.push(r),
        }
    }
    out
}

/// The `prosqlbody` of every pg_proc row that has one.
pub(crate) fn read_sqlbodies(
    c: &Cluster,
    s: &CatalogSnapshot,
) -> Result<HashMap<Oid, Option<String>>> {
    let desc = s.tuple_desc(PG_PROC);
    let Some(i) = desc.iter().position(|a| a.name == "prosqlbody") else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::new();
    for t in c.scan(s.locator(c, PG_PROC)?)? {
        let t = t?;
        // Built-in bodies are often compressed or TOASTed; deform
        // detoasts them.
        let v = t.deform(c, s, &desc[..=i])?;
        let oid = v[0].as_ref().map_or(0, |d| d.as_oid());
        if let Some(d) = &v[i] {
            let b = String::from_utf8_lossy(d.as_bytes()).into_owned();
            out.insert(oid, Some(b));
        }
    }
    Ok(out)
}

impl Writer<'_> {
    fn depend_n(&self, objid: Oid, r: (Oid, Oid, i32)) -> Result<()> {
        if is_pinned(r.0, r.1) {
            return Ok(());
        }
        self.insert(
            PG_DEPEND,
            vec![
                ("classid", oid(PG_PROC)),
                ("objid", oid(objid)),
                ("objsubid", int4(0)),
                ("refclassid", oid(r.0)),
                ("refobjid", oid(r.1)),
                ("refobjsubid", int4(r.2)),
                ("deptype", ch(b'n')),
            ],
        )
        .map(drop)
    }

    /// `recordDependencyOnOwner`.
    fn owner_dep(&self, objid: Oid, owner: Oid) -> Result<()> {
        if owner == BOOTSTRAP_SUPERUSERID {
            return Ok(());
        }
        self.insert(
            PG_SHDEPEND,
            vec![
                ("dbid", oid(self.snap.db.oid)),
                ("classid", oid(PG_PROC)),
                ("objid", oid(objid)),
                ("objsubid", int4(0)),
                ("refclassid", oid(PG_AUTHID)),
                ("refobjid", oid(owner)),
                ("deptype", ch(b'o')),
            ],
        )
        .map(drop)
    }
}

fn cache_lookup_failed(o: Oid) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "cache lookup failed for function %u", o
    )
}

impl CatalogSnapshot {
    /// LANGOID
    pub fn language(&self, oid: Oid) -> Option<&PgLanguage> {
        self.rows.language.iter().find(|l| l.oid == oid)
    }
    /// LANGNAME
    pub fn language_by_name(&self, name: &str) -> Option<&PgLanguage> {
        self.rows.language.iter().find(|l| l.lanname == name)
    }

    /// A function's `prosqlbody`: `None` if it has none, `Some(None)` if
    /// it couldn't be read (compressed or TOASTed).
    pub fn proc_sqlbody(&self, proc: Oid) -> Option<Option<&str>> {
        self.rows.sqlbody.get(&proc).map(|b| b.as_deref())
    }

    /// PROCNAMEARGSNSP
    pub fn proc_by_signature(&self, name: &str, argtypes: &[Oid], nsp: Oid) -> Option<&PgProc> {
        self.procs_named(name)
            .find(|p| p.pronamespace == nsp && p.proargtypes == argtypes)
    }

    /// `ProcedureCreate` for a new function: insert the pg_proc row and
    /// its dependencies. Returns the new OID and snapshot.
    pub fn create_proc(&self, x: &Transaction, d: &ProcDef) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let procoid = self.new_oid(x, |o| self.proc(o).is_some())?;
        let mut vals = proc_vals(d);
        vals.push(("oid", oid(procoid)));
        vals.push(("proowner", oid(d.owner)));
        let (proacl, new_acl) =
            self.new_object_acl(crate::AclKind::Function, b'f', d.owner, d.namespace);
        vals.push(("proacl", proacl));
        let mut rows = self.rows.clone();
        rows.proc.push(w.insert_row::<PgProc>(vals)?);
        self.record_new_acl(x, &mut rows, PG_PROC, procoid, d.owner, &new_acl)?;
        for r in proc_deps(d) {
            w.depend_n(procoid, r)?;
        }
        w.owner_dep(procoid, d.owner)?;
        if let Some(b) = &d.sqlbody {
            std::sync::Arc::make_mut(&mut rows.sqlbody).insert(procoid, Some(b.clone()));
        }
        Ok((procoid, CatalogSnapshot::new(self.db, rows)))
    }

    /// The pg_proc tuple of `proc`: its TID and all its values.
    fn proc_tuple(
        &self,
        x: &Transaction,
        proc: Oid,
    ) -> Result<(storage::heap::Tid, Vec<Option<Datum>>)> {
        let desc = self.tuple_desc(PG_PROC);
        let snap = x.snapshot();
        for t in x.scan(self.locator(x.cluster(), PG_PROC)?, &snap)? {
            let t = t?;
            if t.deform(x.cluster(), self, &desc[..1])?[0]
                .as_ref()
                .map(|d| d.as_oid())
                == Some(proc)
            {
                return Ok((t.tid, t.deform(x.cluster(), self, &desc)?));
            }
        }
        Err(cache_lookup_failed(proc))
    }

    /// Update `proc`'s pg_proc row with `vals` (by column name) and return
    /// the new typed row (`CatalogTupleUpdate`).
    fn update_proc_row(&self, x: &Transaction, proc: Oid, vals: &Vals) -> Result<PgProc> {
        let desc = self.tuple_desc(PG_PROC);
        let (tid, mut values) = self.proc_tuple(x, proc)?;
        for (n, v) in vals {
            let i = desc
                .iter()
                .position(|a| a.name == *n)
                .expect("pg_proc column");
            values[i] = v.clone();
        }
        let loc = self.write_locator(x, PG_PROC)?;
        if self
            .tuple_update(x, PG_PROC, loc, tid, &desc, &values)?
            .is_err()
        {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "tuple concurrently updated"
            ));
        }
        let picked: Vec<Option<Datum>> = PgProc::COLUMNS
            .iter()
            .map(|c| values[desc.iter().position(|a| a.name == *c).unwrap()].clone())
            .collect();
        Ok(PgProc::from_values(&picked).expect("row we just built"))
    }

    fn with_proc(&self, row: PgProc, sqlbody: Option<Option<String>>) -> CatalogSnapshot {
        let mut rows = self.rows.clone();
        let o = row.oid;
        if let Some(p) = rows.proc.iter_mut().find(|p| p.oid == o) {
            *p = row;
        }
        match sqlbody {
            Some(Some(b)) => _ = std::sync::Arc::make_mut(&mut rows.sqlbody).insert(o, Some(b)),
            Some(None) if rows.sqlbody.contains_key(&o) => {
                std::sync::Arc::make_mut(&mut rows.sqlbody).remove(&o);
            }
            Some(None) => {}
            None => {}
        }
        CatalogSnapshot::new(self.db, rows)
    }

    /// CREATE OR REPLACE of existing function `proc`: overwrite its row
    /// (keeping oid, owner and ACL) and redo its pg_depend rows.
    pub fn replace_proc(&self, x: &Transaction, proc: Oid, d: &ProcDef) -> Result<CatalogSnapshot> {
        let row = self.update_proc_row(x, proc, &proc_vals(d))?;
        // deleteDependencyRecordsFor(..., skipExtensionDeps = true)
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o_(v, 0) == PG_PROC
                && o_(v, 1) == proc
                && v[6].as_ref().map(|d| d.as_char()) != Some(b'e')
        })?;
        let w = Writer { snap: self, x };
        for r in proc_deps(d) {
            w.depend_n(proc, r)?;
        }
        Ok(self.with_proc(row, Some(d.sqlbody.clone())))
    }

    /// ALTER FUNCTION ... (options), RENAME, SET SCHEMA: set these pg_proc
    /// columns. A new `pronamespace` moves the namespace dependency too.
    pub fn alter_proc(&self, x: &Transaction, proc: Oid, vals: &Vals) -> Result<CatalogSnapshot> {
        let old = self
            .proc(proc)
            .ok_or_else(|| cache_lookup_failed(proc))?
            .clone();
        // a new owner takes over the ACL entries of the old one (aclnewowner)
        let new_owner = vals
            .iter()
            .find(|(c, _)| *c == "proowner")
            .and_then(|(_, v)| v.as_ref().map(|d| d.as_oid()))
            .filter(|&n| n != old.proowner);
        let old_acl = new_owner.and_then(|_| self.acl(PG_PROC, proc, 0).cloned());
        let new_acl = old_acl
            .as_ref()
            .zip(new_owner)
            .map(|(a, n)| CatalogSnapshot::aclnewowner(a, old.proowner, n));
        let mut vals = vals.clone();
        if let Some(a) = &new_acl {
            vals.push(("proacl", Some(crate::acl_to_datum(a))));
        }
        let row = self.update_proc_row(x, proc, &vals)?;
        if row.pronamespace != old.pronamespace {
            self.delete_where(x, PG_DEPEND, 5, |v| {
                o_(v, 0) == PG_PROC && o_(v, 1) == proc && o_(v, 3) == PG_NAMESPACE
            })?;
            Writer { snap: self, x }.depend_n(proc, (PG_NAMESPACE, row.pronamespace, 0))?;
        }
        if row.proowner != old.proowner {
            // changeDependencyOnOwner
            self.delete_where(x, PG_SHDEPEND, 7, |v| {
                o_(v, 0) == self.db.oid
                    && o_(v, 1) == PG_PROC
                    && o_(v, 2) == proc
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
            })?;
            Writer { snap: self, x }.owner_dep(proc, row.proowner)?;
        }
        let mut snap = self.with_proc(row, None);
        if let (Some(o), Some(n), Some(no)) = (&old_acl, &new_acl, new_owner) {
            let strip = |a: &[crate::AclItem], who: Oid| -> Vec<Oid> {
                let mut m = CatalogSnapshot::aclmembers(a);
                m.retain(|&r| r != who);
                m
            };
            self.update_acl_dependencies(
                x,
                PG_PROC,
                proc,
                0,
                0,
                &strip(o, old.proowner),
                &strip(n, no),
            )?;
            snap.rows.acls.insert((PG_PROC, proc, 0), n.clone());
        }
        Ok(snap)
    }

    /// What depends on function `proc`: pg_depend rows referencing it,
    /// as `(classid, objid, objsubid, deptype)`.
    pub fn proc_dependents(&self, x: &Transaction, proc: Oid) -> Result<Vec<(Oid, Oid, i32, u8)>> {
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(self.locator(x.cluster(), PG_DEPEND)?, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            if o_(&v, 3) == PG_PROC && o_(&v, 4) == proc {
                let sub = v[2].as_ref().map_or(0, |d| d.as_i32());
                out.push((
                    o_(&v, 0),
                    o_(&v, 1),
                    sub,
                    v[6].as_ref().map_or(0, |d| d.as_char()),
                ));
            }
        }
        Ok(out)
    }

    /// `RemoveFunctionById` and the dependency cleanup of
    /// `deleteOneObject`: the pg_proc row (and pg_aggregate row), its
    /// pg_depend, pg_shdepend and pg_description rows. Dependents are the
    /// caller's to check (see [`proc_dependents`](Self::proc_dependents)).
    pub fn drop_proc(&self, x: &Transaction, proc: Oid) -> Result<CatalogSnapshot> {
        self.delete_where(x, PG_PROC, 1, |v| o_(v, 0) == proc)?;
        self.delete_where(x, PG_AGGREGATE, 1, |v| o_(v, 0) == proc)?;
        self.delete_where(x, PG_DEPEND, 5, |v| {
            (o_(v, 0) == PG_PROC && o_(v, 1) == proc) || (o_(v, 3) == PG_PROC && o_(v, 4) == proc)
        })?;
        self.delete_where(x, PG_DESCRIPTION, 2, |v| {
            o_(v, 0) == proc && o_(v, 1) == PG_PROC
        })?;
        self.delete_seclabels(x, |c, i, _| c == PG_PROC && i == proc)?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o_(v, 0) == self.db.oid && o_(v, 1) == PG_PROC && o_(v, 2) == proc
        })?;
        let mut rows = self.rows.clone();
        rows.proc.retain(|p| p.oid != proc);
        rows.aggregate.retain(|a| a.aggfnoid != proc);
        if rows.sqlbody.contains_key(&proc) {
            std::sync::Arc::make_mut(&mut rows.sqlbody).remove(&proc);
        }
        rows.acls.remove(&(PG_PROC, proc, 0));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

fn o_(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}
