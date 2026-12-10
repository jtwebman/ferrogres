//! The catalog side of CREATE/ALTER/DROP OPERATOR, OPERATOR CLASS and
//! OPERATOR FAMILY: pg_operator rows (src/backend/catalog/pg_operator.c
//! `OperatorShellMake`, `OperatorCreate` row writing, `UpdateOperatorLinks`,
//! `makeOperatorDependencies`), pg_opfamily/pg_opclass/pg_amop/pg_amproc rows
//! and their dependencies (src/backend/commands/opclasscmds.c
//! `CreateOpFamily`, `DefineOpClass`, `storeOperators`, `storeProcedures`;
//! `btadjustmembers`/`hashadjustmembers` for which dependencies a member
//! gets) and deletion (`RemoveOperatorById` and friends, called from
//! `drop_type_objects`). Validation and name lookup are the query crate's
//! job. Like `ddl`, no catalog index entries are written.

use crate::ddl::{
    BOOTSTRAP_SUPERUSERID, PG_AUTHID, PG_DEPEND, PG_NAMESPACE, PG_SHDEPEND, PG_TYPE, Vals, Writer,
    boolean, ch, int2, int4, is_pinned, name, oid,
};
use crate::{CatalogSnapshot, DropPlan, PgAmop, PgAmproc, PgOpclass, PgOperator, PgOpfamily, Rows};
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

pub const PG_OPERATOR: Oid = 2617;
pub const PG_OPFAMILY: Oid = 2753;
pub const PG_OPCLASS: Oid = 2616;
pub const PG_AMOP: Oid = 2602;
pub const PG_AMPROC: Oid = 2603;
pub const PG_AM: Oid = 2601;
const PG_PROC: Oid = 1255;

/// An operator class or family member (`OpFamilyMember`): an operator or a
/// support function with its strategy/support number and data types.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FamilyMember {
    pub is_func: bool,
    pub object: Oid,
    pub number: i32,
    pub lefttype: Oid,
    pub righttype: Oid,
    /// For ordering operators: the btree family they sort by.
    pub sortfamily: Oid,
}

/// `CREATE OPERATOR CLASS`, resolved.
#[derive(Clone, Debug)]
pub struct OpclassDef {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub am: Oid,
    pub family: Oid,
    pub intype: Oid,
    pub is_default: bool,
    /// 0 if the key type is the input type.
    pub keytype: Oid,
    pub operators: Vec<FamilyMember>,
    pub procs: Vec<FamilyMember>,
}

/// Where a member's dependency on its opclass/opfamily goes
/// (`ref_is_hard`, `ref_is_family`, `refobjid`).
#[derive(Clone, Copy, Debug)]
struct MemberRef {
    hard: bool,
    family: bool,
    refobj: Oid,
}

fn oper_vals(o: &PgOperator) -> Vals {
    vec![
        ("oprname", name(&o.oprname)),
        ("oprnamespace", oid(o.oprnamespace)),
        ("oprowner", oid(o.oprowner)),
        ("oprkind", ch(o.oprkind)),
        ("oprcanmerge", boolean(o.oprcanmerge)),
        ("oprcanhash", boolean(o.oprcanhash)),
        ("oprleft", oid(o.oprleft)),
        ("oprright", oid(o.oprright)),
        ("oprresult", oid(o.oprresult)),
        ("oprcom", oid(o.oprcom)),
        ("oprnegate", oid(o.oprnegate)),
        ("oprcode", oid(o.oprcode)),
        ("oprrest", oid(o.oprrest)),
        ("oprjoin", oid(o.oprjoin)),
    ]
}

pub(crate) fn o_(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

pub(crate) fn replace<T>(v: &mut [T], hit: impl Fn(&T) -> bool, new: T) {
    if let Some(r) = v.iter_mut().find(|r| hit(r)) {
        *r = new;
    }
}

/// `recordDependencyOnOwner` (class, object, owner), skipping the
/// bootstrap superuser.
pub(crate) fn owner_dep(w: &Writer, class: Oid, objid: Oid, owner: Oid) -> Result<()> {
    if owner == BOOTSTRAP_SUPERUSERID {
        return Ok(());
    }
    w.insert(
        PG_SHDEPEND,
        vec![
            ("dbid", oid(w.snap.db.oid)),
            ("classid", oid(class)),
            ("objid", oid(objid)),
            ("objsubid", int4(0)),
            ("refclassid", oid(PG_AUTHID)),
            ("refobjid", oid(owner)),
            ("deptype", ch(b'o')),
        ],
    )
    .map(drop)
}

/// `record_object_address_dependencies`: sorted, without duplicates.
pub(crate) fn record_deps(
    w: &Writer,
    class: Oid,
    objid: Oid,
    mut refs: Vec<(Oid, Oid)>,
    ty: u8,
) -> Result<()> {
    refs.sort_unstable();
    refs.dedup();
    for (c, o) in refs {
        w.depend((class, objid, 0), (c, o, 0), ty)?;
    }
    Ok(())
}

impl CatalogSnapshot {
    /// A copy of this snapshot (rows and indexes).
    pub fn clone_snapshot(&self) -> CatalogSnapshot {
        CatalogSnapshot::new(self.db, self.rows.clone())
    }

    /// `makeOperatorDependencies`: with `is_update`, the old rows go first
    /// (except extension membership).
    fn operator_deps(&self, x: &Transaction, op: &PgOperator, is_update: bool) -> Result<()> {
        if is_update {
            self.delete_where(x, PG_DEPEND, 7, |v| {
                o_(v, 0) == PG_OPERATOR
                    && o_(v, 1) == op.oid
                    && v[6].as_ref().map(|d| d.as_char()) != Some(b'e')
            })?;
            self.delete_where(x, PG_SHDEPEND, 3, |v| {
                o_(v, 0) == self.db.oid && o_(v, 1) == PG_OPERATOR && o_(v, 2) == op.oid
            })?;
        }
        let w = Writer { snap: self, x };
        let mut refs = vec![(PG_NAMESPACE, op.oprnamespace)];
        for t in [op.oprleft, op.oprright, op.oprresult] {
            if t != 0 {
                refs.push((PG_TYPE, t));
            }
        }
        for p in [op.oprcode, op.oprrest, op.oprjoin] {
            if p != 0 {
                refs.push((PG_PROC, p));
            }
        }
        record_deps(&w, PG_OPERATOR, op.oid, refs, b'n')?;
        owner_dep(&w, PG_OPERATOR, op.oid, op.oprowner)
    }

    /// Insert a pg_operator row (`OperatorShellMake` or the insert of
    /// `OperatorCreate`; a shell has `oprresult` 0) with its dependencies,
    /// and make it visible. The row's `oid` is ignored.
    pub fn operator_insert(
        &self,
        x: &Transaction,
        o: &PgOperator,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.oper(i).is_some())?;
        let mut vals = oper_vals(o);
        vals.push(("oid", oid(id)));
        let row: PgOperator = w.insert_row(vals)?;
        self.operator_deps(x, &row, false)?;
        let mut rows = self.rows.clone();
        rows.operator.push(row);
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// Overwrite the pg_operator row `o.oid` (filling in a shell, ALTER
    /// OPERATOR, the link updates). `redo_deps`: `makeOperatorDependencies`
    /// with `isUpdate`.
    pub fn operator_update(
        &self,
        x: &Transaction,
        o: &PgOperator,
        redo_deps: bool,
    ) -> Result<CatalogSnapshot> {
        let row: PgOperator = self.update_catalog_row(x, PG_OPERATOR, o.oid, &oper_vals(o))?;
        if redo_deps {
            self.operator_deps(x, &row, true)?;
        }
        let mut rows = self.rows.clone();
        replace(&mut rows.operator, |r| r.oid == o.oid, row);
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER ... OWNER / SET SCHEMA / RENAME of an operator, operator class
    /// or family (`class`): set these columns, and move the dependencies
    /// that follow (`changeDependencyFor`, `changeDependencyOnOwner`).
    pub fn alter_op_object(
        &self,
        x: &Transaction,
        class: Oid,
        objid: Oid,
        vals: &Vals,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let (old_nsp, old_owner, new_nsp, new_owner);
        match class {
            PG_OPERATOR => {
                let old = self
                    .oper(objid)
                    .ok_or_else(|| lookup_failed("operator", objid))?;
                (old_nsp, old_owner) = (old.oprnamespace, old.oprowner);
                let r: PgOperator = self.update_catalog_row(x, class, objid, vals)?;
                (new_nsp, new_owner) = (r.oprnamespace, r.oprowner);
                replace(&mut rows.operator, |o| o.oid == objid, r);
            }
            PG_OPCLASS => {
                let old = self
                    .opclass(objid)
                    .ok_or_else(|| lookup_failed("opclass", objid))?;
                (old_nsp, old_owner) = (old.opcnamespace, old.opcowner);
                let r: PgOpclass = self.update_catalog_row(x, class, objid, vals)?;
                (new_nsp, new_owner) = (r.opcnamespace, r.opcowner);
                replace(&mut rows.opclass, |o| o.oid == objid, r);
            }
            _ => {
                let old = self
                    .opfamily(objid)
                    .ok_or_else(|| lookup_failed("opfamily", objid))?;
                (old_nsp, old_owner) = (old.opfnamespace, old.opfowner);
                let r: PgOpfamily = self.update_catalog_row(x, class, objid, vals)?;
                (new_nsp, new_owner) = (r.opfnamespace, r.opfowner);
                replace(&mut rows.opfamily, |o| o.oid == objid, r);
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

    /// `CreateOpFamily`.
    pub fn opfamily_insert(
        &self,
        x: &Transaction,
        am: Oid,
        opfname: &str,
        ns: Oid,
        owner: Oid,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.opfamily(i).is_some())?;
        let row: PgOpfamily = w.insert_row(vec![
            ("oid", oid(id)),
            ("opfmethod", oid(am)),
            ("opfname", name(opfname)),
            ("opfnamespace", oid(ns)),
            ("opfowner", oid(owner)),
        ])?;
        w.depend((PG_OPFAMILY, id, 0), (PG_AM, am, 0), b'a')?;
        w.depend((PG_OPFAMILY, id, 0), (PG_NAMESPACE, ns, 0), b'n')?;
        owner_dep(&w, PG_OPFAMILY, id, owner)?;
        let mut rows = self.rows.clone();
        rows.opfamily.push(row);
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `opclass_for_family_datatype` (amvalidate.c).
    fn opclass_for_family_datatype(&self, am: Oid, family: Oid, typ: Oid) -> Oid {
        self.rows
            .opclass
            .iter()
            .find(|c| c.opcmethod == am && c.opcfamily == family && c.opcintype == typ)
            .map_or(0, |c| c.oid)
    }

    /// `btadjustmembers` / `hashadjustmembers`: what each member (operators,
    /// then functions) depends on. `self` has the new opclass row.
    fn adjust_members(
        &self,
        am: Oid,
        family: Oid,
        mut opclass: Oid,
        members: &[&FamilyMember],
    ) -> Vec<MemberRef> {
        let mut opcintype = if opclass != 0 {
            self.opclass(opclass).map_or(0, |c| c.opcintype)
        } else {
            0
        };
        // BTORDER_PROC and HASHSTANDARD_PROC are both 1.
        let loose = MemberRef {
            hard: false,
            family: true,
            refobj: family,
        };
        // gistadjustmembers / ginadjustmembers: operators are always loose;
        // the required support functions are hard (on the opclass, or on
        // the whole family in ALTER OPERATOR FAMILY), the optional ones loose.
        if am == 783 || am == 2742 {
            let required: &[i32] = if am == 783 { &[1, 2, 5, 6, 7] } else { &[2, 3] };
            return members
                .iter()
                .map(|m| {
                    if !m.is_func || !required.contains(&m.number) {
                        loose
                    } else if opclass != 0 {
                        MemberRef {
                            hard: true,
                            family: false,
                            refobj: opclass,
                        }
                    } else {
                        MemberRef {
                            hard: true,
                            ..loose
                        }
                    }
                })
                .collect();
        }
        // spgadjustmembers: like gist/gin, with functions 1..5 required;
        // brin has no amadjustmembers: everything hangs on the opclass
        if am == 4000 || am == 3580 {
            return members
                .iter()
                .map(|m| {
                    let hard = if am == 4000 {
                        m.is_func && (1..=5).contains(&m.number)
                    } else {
                        opclass != 0
                    };
                    match (hard, opclass) {
                        (true, 0) => MemberRef {
                            hard: true,
                            ..loose
                        },
                        (true, c) => MemberRef {
                            hard: true,
                            family: false,
                            refobj: c,
                        },
                        _ => loose,
                    }
                })
                .collect();
        }
        members
            .iter()
            .map(|m| {
                if (m.is_func && m.number != 1) || m.lefttype != m.righttype {
                    return loose;
                }
                if m.lefttype != opcintype {
                    opcintype = m.lefttype;
                    opclass = self.opclass_for_family_datatype(am, family, opcintype);
                }
                if opclass != 0 {
                    MemberRef {
                        hard: true,
                        family: false,
                        refobj: opclass,
                    }
                } else {
                    loose
                }
            })
            .collect()
    }

    /// `typeDepNeeded`.
    fn type_dep_needed(&self, typ: Oid, m: &FamilyMember) -> bool {
        if is_pinned(PG_TYPE, typ) {
            return false;
        }
        if m.is_func {
            !self
                .proc(m.object)
                .is_some_and(|p| p.proargtypes.contains(&typ))
        } else {
            !self
                .oper(m.object)
                .is_some_and(|o| o.oprleft == typ || o.oprright == typ)
        }
    }

    /// `storeOperators` and `storeProcedures`: the pg_amop and pg_amproc
    /// rows of the members, in that order, with their dependencies.
    #[allow(clippy::too_many_arguments)]
    fn store_members(
        &self,
        x: &Transaction,
        rows: &mut Rows,
        am: Oid,
        family: Oid,
        ops: &[FamilyMember],
        procs: &[FamilyMember],
        refs: &[MemberRef],
    ) -> Result<()> {
        let w = Writer { snap: self, x };
        let (op_refs, proc_refs) = refs.split_at(ops.len());
        for (m, r) in ops.iter().zip(op_refs) {
            let purpose = if m.sortfamily != 0 { b'o' } else { b's' };
            // the unique indexes of pg_amop
            if rows.amop.iter().any(|a| {
                (
                    a.amopfamily,
                    a.amoplefttype,
                    a.amoprighttype,
                    a.amopstrategy as i32,
                ) == (family, m.lefttype, m.righttype, m.number)
            }) {
                return Err(unique_violation(
                    "pg_amop",
                    "pg_amop_fam_strat_index",
                    "amopfamily, amoplefttype, amoprighttype, amopstrategy",
                    format!("{family}, {}, {}, {}", m.lefttype, m.righttype, m.number),
                ));
            }
            if rows
                .amop
                .iter()
                .any(|a| (a.amopopr, a.amoppurpose, a.amopfamily) == (m.object, purpose, family))
            {
                return Err(unique_violation(
                    "pg_amop",
                    "pg_amop_opr_fam_index",
                    "amopopr, amoppurpose, amopfamily",
                    format!("{}, {}, {family}", m.object, purpose as char),
                ));
            }
            let id = self.new_oid(x, |i| rows.amop.iter().any(|a| a.oid == i))?;
            let row: PgAmop = w.insert_row(vec![
                ("oid", oid(id)),
                ("amopfamily", oid(family)),
                ("amoplefttype", oid(m.lefttype)),
                ("amoprighttype", oid(m.righttype)),
                ("amopstrategy", int2(m.number as i16)),
                ("amoppurpose", ch(purpose)),
                ("amopopr", oid(m.object)),
                ("amopmethod", oid(am)),
                ("amopsortfamily", oid(m.sortfamily)),
            ])?;
            rows.amop.push(row);
            self.member_deps(&w, PG_AMOP, id, m, r, m.sortfamily)?;
        }
        for (m, r) in procs.iter().zip(proc_refs) {
            if rows.amproc.iter().any(|a| {
                (
                    a.amprocfamily,
                    a.amproclefttype,
                    a.amprocrighttype,
                    a.amprocnum as i32,
                ) == (family, m.lefttype, m.righttype, m.number)
            }) {
                return Err(unique_violation(
                    "pg_amproc",
                    "pg_amproc_fam_proc_index",
                    "amprocfamily, amproclefttype, amprocrighttype, amprocnum",
                    format!("{family}, {}, {}, {}", m.lefttype, m.righttype, m.number),
                ));
            }
            let id = self.new_oid(x, |i| rows.amproc.iter().any(|a| a.oid == i))?;
            let row: PgAmproc = w.insert_row(vec![
                ("oid", oid(id)),
                ("amprocfamily", oid(family)),
                ("amproclefttype", oid(m.lefttype)),
                ("amprocrighttype", oid(m.righttype)),
                ("amprocnum", int2(m.number as i16)),
                ("amproc", oid(m.object)),
            ])?;
            rows.amproc.push(row);
            self.member_deps(&w, PG_AMPROC, id, m, r, 0)?;
        }
        Ok(())
    }

    fn member_deps(
        &self,
        w: &Writer,
        class: Oid,
        id: Oid,
        m: &FamilyMember,
        r: &MemberRef,
        sortfamily: Oid,
    ) -> Result<()> {
        let me = (class, id, 0);
        let soft = if r.hard { b'n' } else { b'a' };
        let (objclass, objclass_dep) = if m.is_func {
            (PG_PROC, soft)
        } else {
            (PG_OPERATOR, soft)
        };
        w.depend(me, (objclass, m.object, 0), objclass_dep)?;
        let rc = if r.family { PG_OPFAMILY } else { PG_OPCLASS };
        w.depend(me, (rc, r.refobj, 0), if r.hard { b'i' } else { b'a' })?;
        if self.type_dep_needed(m.lefttype, m) {
            w.depend(me, (PG_TYPE, m.lefttype, 0), soft)?;
        }
        if m.lefttype != m.righttype && self.type_dep_needed(m.righttype, m) {
            w.depend(me, (PG_TYPE, m.righttype, 0), soft)?;
        }
        if sortfamily != 0 {
            w.depend(me, (PG_OPFAMILY, sortfamily, 0), soft)?;
        }
        Ok(())
    }

    /// The insert part of `DefineOpClass`: pg_opclass row, members, and the
    /// class's own dependencies. The family exists already.
    pub fn create_opclass(
        &self,
        x: &Transaction,
        d: &OpclassDef,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.opclass(i).is_some())?;
        let row: PgOpclass = w.insert_row(vec![
            ("oid", oid(id)),
            ("opcmethod", oid(d.am)),
            ("opcname", name(&d.name)),
            ("opcnamespace", oid(d.namespace)),
            ("opcowner", oid(d.owner)),
            ("opcfamily", oid(d.family)),
            ("opcintype", oid(d.intype)),
            ("opcdefault", boolean(d.is_default)),
            ("opckeytype", oid(d.keytype)),
        ])?;
        let mut rows = self.rows.clone();
        rows.opclass.push(row);
        let with_class = CatalogSnapshot::new(self.db, rows.clone());
        let all: Vec<&FamilyMember> = d.operators.iter().chain(&d.procs).collect();
        let refs = with_class.adjust_members(d.am, d.family, id, &all);
        with_class.store_members(x, &mut rows, d.am, d.family, &d.operators, &d.procs, &refs)?;
        // recordDependencyOn calls, in stock's order
        w.depend((PG_OPCLASS, id, 0), (PG_NAMESPACE, d.namespace, 0), b'n')?;
        w.depend((PG_OPCLASS, id, 0), (PG_OPFAMILY, d.family, 0), b'a')?;
        w.depend((PG_OPCLASS, id, 0), (PG_TYPE, d.intype, 0), b'n')?;
        if d.keytype != 0 {
            w.depend((PG_OPCLASS, id, 0), (PG_TYPE, d.keytype, 0), b'n')?;
        }
        owner_dep(&w, PG_OPCLASS, id, d.owner)?;
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterOpFamilyAdd`'s stores: members added to a family, all loose
    /// unless a same-type opclass of the family can own them.
    pub fn add_family_members(
        &self,
        x: &Transaction,
        am: Oid,
        family: Oid,
        ops: &[FamilyMember],
        procs: &[FamilyMember],
    ) -> Result<CatalogSnapshot> {
        let all: Vec<&FamilyMember> = ops.iter().chain(procs).collect();
        let refs = self.adjust_members(am, family, 0, &all);
        let mut rows = self.rows.clone();
        self.store_members(x, &mut rows, am, family, ops, procs, &refs)?;
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RemoveOperatorById` etc. for the operators, operator classes and
    /// families, and the pg_amop/pg_amproc rows of `plan` (`UpdateOperatorLinks`
    /// with `isDelete` first). Returns the snapshot without them.
    pub(crate) fn drop_op_objects(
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
        let (ops, opcs, opfs, amops, amprocs) = (
            ids(PG_OPERATOR),
            ids(PG_OPCLASS),
            ids(PG_OPFAMILY),
            ids(PG_AMOP),
            ids(PG_AMPROC),
        );
        let mut cur = CatalogSnapshot::new(self.db, self.rows.clone());
        if ops.is_empty()
            && opcs.is_empty()
            && opfs.is_empty()
            && amops.is_empty()
            && amprocs.is_empty()
        {
            return Ok(cur);
        }
        for &op in &ops {
            let Some(o) = cur.oper(op).cloned() else {
                continue;
            };
            for other in [o.oprcom, o.oprnegate] {
                if other == 0 || ops.contains(&other) {
                    continue;
                }
                let Some(mut t) = cur.oper(other).cloned() else {
                    continue;
                };
                if o.oprcom == other {
                    t.oprcom = 0;
                }
                if o.oprnegate == other {
                    t.oprnegate = 0;
                }
                // (stock clears the link whatever it points at)
                cur = cur.operator_update(x, &t, false)?;
            }
        }
        cur.delete_where(x, PG_AMOP, 1, |v| amops.contains(&o_(v, 0)))?;
        cur.delete_where(x, PG_AMPROC, 1, |v| amprocs.contains(&o_(v, 0)))?;
        cur.delete_where(x, PG_OPERATOR, 1, |v| ops.contains(&o_(v, 0)))?;
        cur.delete_where(x, PG_OPCLASS, 1, |v| opcs.contains(&o_(v, 0)))?;
        cur.delete_where(x, PG_OPFAMILY, 1, |v| opfs.contains(&o_(v, 0)))?;
        let mut rows = cur.rows.clone();
        rows.amop.retain(|a| !amops.contains(&a.oid));
        rows.amproc.retain(|a| !amprocs.contains(&a.oid));
        rows.operator.retain(|a| !ops.contains(&a.oid));
        rows.opclass.retain(|a| !opcs.contains(&a.oid));
        rows.opfamily.retain(|a| !opfs.contains(&a.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// AMOP rows of a family, for ALTER ... DROP and descriptions.
    pub fn amop_by_id(&self, id: Oid) -> Option<&PgAmop> {
        self.rows.amop.iter().find(|a| a.oid == id)
    }

    pub fn amproc_by_id(&self, id: Oid) -> Option<&PgAmproc> {
        self.rows.amproc.iter().find(|a| a.oid == id)
    }

    /// The `pg_amop` entries of a family.
    pub fn family_amops(&self, family: Oid) -> impl Iterator<Item = &PgAmop> {
        self.rows
            .amop
            .iter()
            .filter(move |a| a.amopfamily == family)
    }

    /// The `pg_amproc` entries of a family.
    pub fn family_amprocs(&self, family: Oid) -> impl Iterator<Item = &PgAmproc> {
        self.rows
            .amproc
            .iter()
            .filter(move |a| a.amprocfamily == family)
    }

    /// The operator classes of a family.
    pub fn family_opclasses(&self, family: Oid) -> impl Iterator<Item = &PgOpclass> {
        self.rows
            .opclass
            .iter()
            .filter(move |c| c.opcfamily == family)
    }
}

/// The error a unique index of a catalog gives.
pub(crate) fn unique_violation(
    table: &str,
    index: &str,
    cols: &str,
    vals: String,
) -> errors::PgError {
    let mut e = error!(
        sqlstate::UNIQUE_VIOLATION,
        "duplicate key value violates unique constraint \"%s\"", index
    )
    .detail("Key (%s)=(%s) already exists.", errors::args![cols, vals]);
    e.schema = Some("pg_catalog".into());
    e.table = Some(table.into());
    e.constraint = Some(index.into());
    e
}

fn lookup_failed(what: &str, id: Oid) -> errors::PgError {
    match what {
        "operator" => error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for operator %u", id
        ),
        "opclass" => error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for operator class %u", id
        ),
        _ => error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for operator family %u", id
        ),
    }
}
