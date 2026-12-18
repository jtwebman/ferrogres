//! CREATE DOMAIN and ALTER DOMAIN: the catalog rows of typecmds.c
//! `DefineDomain`, `domainAddCheckConstraint`/`domainAddNotNullConstraint`,
//! `AlterDomainDefault`/`AlterDomainNotNull`, with pg_type.c `TypeCreate`
//! and `GenerateTypeDependencies`. A child module of `typecmds`.

use super::*;
use crate::constraint::constraint_vals;
use crate::ddl::text;
use crate::opcmds::{owner_dep, record_deps};

const DEFAULT_COLLATION_OID: Oid = 100;
const PG_COLLATION: Oid = 3456;

/// A new domain, resolved (`DefineDomain`).
#[derive(Clone, Debug)]
pub struct DomainDef {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub base: Oid,
    pub basemod: i32,
    pub ndims: i32,
    pub collation: Oid,
    pub notnull: bool,
    /// `typdefault` (text) and `typdefaultbin` (`nodeToString`).
    pub default: Option<(String, String)>,
    /// What the default expression uses.
    pub default_deps: Vec<(Oid, Oid, i32)>,
}

fn set(vals: &mut Vals, k: &str, v: Option<Datum>) {
    if let Some(e) = vals.iter_mut().find(|e| e.0 == k) {
        e.1 = v;
    }
}

impl CatalogSnapshot {
    /// The dependencies `GenerateTypeDependencies` records for domain `row`.
    fn domain_deps(
        &self,
        w: &Writer,
        row: &PgType,
        default_deps: &[(Oid, Oid, i32)],
    ) -> Result<()> {
        let me = (PG_TYPE, row.oid, 0);
        owner_dep(w, PG_TYPE, row.oid, row.typowner)?;
        let mut refs = vec![(PG_NAMESPACE, row.typnamespace)];
        for p in [
            row.typinput,
            row.typoutput,
            row.typreceive,
            row.typsend,
            row.typanalyze,
        ] {
            if p != 0 {
                refs.push((PG_PROC, p));
            }
        }
        refs.push((PG_TYPE, row.typbasetype));
        if row.typcollation != 0 && row.typcollation != DEFAULT_COLLATION_OID {
            refs.push((PG_COLLATION, row.typcollation));
        }
        record_deps(w, PG_TYPE, row.oid, refs, b'n')?;
        let mut d = default_deps.to_vec();
        d.sort_unstable();
        d.dedup();
        for r in d {
            w.depend(me, r, b'n')?;
        }
        Ok(())
    }

    /// `DefineDomain`'s `TypeCreate` calls: the domain and its array type.
    pub fn create_domain(&self, x: &Transaction, d: &DomainDef) -> Result<(Oid, CatalogSnapshot)> {
        let base = self
            .typ(d.base)
            .ok_or_else(|| crate::lookup_failed(d.base))?
            .clone();
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let array_oid = self.array_type_oid(x, &[])?;
        let id = self.type_oid(x, &[array_oid])?;
        let spec = TypeSpec {
            oid: id,
            name: d.name.clone(),
            namespace: d.namespace,
            owner: d.owner,
            len: base.typlen,
            byval: base.typbyval,
            typtype: b'd',
            category: base.typcategory,
            relid: 0,
            subscript: 0,
            elem: 0,
            array: array_oid,
            io: ["domain_in", "", "domain_recv", ""],
            analyze: "",
            align: base.typalign,
            storage: base.typstorage,
        };
        let mut vals = self.type_row_vals(&spec, id, true);
        set(&mut vals, "typdelim", ch(base.typdelim));
        set(&mut vals, "typoutput", oid(base.typoutput));
        set(&mut vals, "typsend", oid(base.typsend));
        set(&mut vals, "typanalyze", oid(base.typanalyze));
        set(&mut vals, "typnotnull", boolean(d.notnull));
        set(&mut vals, "typbasetype", oid(d.base));
        set(&mut vals, "typtypmod", int4(d.basemod));
        set(&mut vals, "typndims", int4(d.ndims));
        set(&mut vals, "typcollation", oid(d.collation));
        if let Some((dtext, bin)) = &d.default {
            set(&mut vals, "typdefault", text(dtext));
            set(&mut vals, "typdefaultbin", text(bin));
        }
        let (typacl, new_acl) =
            self.new_object_acl(crate::AclKind::Type, b'T', d.owner, d.namespace);
        set(&mut vals, "typacl", typacl);
        let row = w.insert_row::<PgType>(vals)?;
        rows.typ.push(row.clone());
        self.record_new_acl(x, &mut rows, PG_TYPE, id, d.owner, &new_acl)?;
        self.domain_deps(&w, &row, &d.default_deps)?;

        let align = if base.typalign == b'd' { b'd' } else { b'i' };
        let arr = self.array_spec(
            self.make_array_type_name(&d.name, d.namespace),
            d.namespace,
            d.owner,
            id,
            array_oid,
            align,
        );
        self.type_create(&w, &mut rows, &arr, false, true)?;
        x.command_counter_increment()?; // the array row must be visible
        let extra: Vals = vec![
            ("typdelim", ch(base.typdelim)),
            ("typcollation", oid(d.collation)),
        ];
        let arow: PgType = self.update_catalog_row(x, PG_TYPE, array_oid, &extra)?;
        {
            if let Some(r) = rows.typ.find_mut(array_oid) {
                *r = arow;
            }
        };
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `domainAddCheckConstraint` / `domainAddNotNullConstraint`: the
    /// pg_constraint row (`contype` `c` with `conbin`, or `n`) and its
    /// dependencies.
    #[allow(clippy::too_many_arguments)]
    pub fn add_domain_constraint(
        &self,
        x: &Transaction,
        domain: Oid,
        name_: &str,
        contype: u8,
        conbin: Option<&str>,
        deps: &[(Oid, Oid, i32)],
        validated: bool,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let nsp = self
            .typ(domain)
            .ok_or_else(|| crate::lookup_failed(domain))?
            .typnamespace;
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let con = self.new_oid(x, |o| self.constraint(o).is_some())?;
        let mut vals = constraint_vals(
            con,
            name_,
            nsp,
            contype,
            (false, false),
            (true, validated),
            0,
            0,
            (true, 0, false),
            &[],
            conbin,
        );
        set(&mut vals, "contypid", oid(domain));
        rows.constraint.push(w.insert_row(vals)?);
        let me = (PG_CONSTRAINT, con, 0);
        w.depend(me, (PG_TYPE, domain, 0), b'a')?;
        let mut deps = deps.to_vec();
        crate::index::sort_deps(&mut deps);
        for d in deps {
            w.depend(me, d, b'n')?;
        }
        Ok((con, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterDomainDefault`: the new default (`None`: drop it), with the
    /// domain's dependencies rebuilt.
    pub fn set_domain_default(
        &self,
        x: &Transaction,
        domain: Oid,
        default: Option<(String, String)>,
        default_deps: &[(Oid, Oid, i32)],
    ) -> Result<CatalogSnapshot> {
        let (dtext, bin) = match &default {
            Some((t, b)) => (text(t), text(b)),
            None => (None, None),
        };
        let vals: Vals = vec![("typdefaultbin", bin), ("typdefault", dtext)];
        let row: PgType = self.update_catalog_row(x, PG_TYPE, domain, &vals)?;
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_TYPE
                && o(v, 1) == domain
                && v[6].as_ref().map(|d| d.as_char()) != Some(b'e')
        })?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o(v, 0) == self.db.oid && o(v, 1) == PG_TYPE && o(v, 2) == domain
        })?;
        let w = Writer { snap: self, x };
        self.domain_deps(&w, &row, default_deps)?;
        let mut rows = self.rows.clone();
        {
            if let Some(r) = rows.typ.find_mut(domain) {
                *r = row;
            }
        };
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `typnotnull` of a domain.
    pub fn set_domain_notnull(
        &self,
        x: &Transaction,
        domain: Oid,
        notnull: bool,
    ) -> Result<CatalogSnapshot> {
        let vals: Vals = vec![("typnotnull", boolean(notnull))];
        let row: PgType = self.update_catalog_row(x, PG_TYPE, domain, &vals)?;
        let mut rows = self.rows.clone();
        {
            if let Some(r) = rows.typ.find_mut(domain) {
                *r = row;
            }
        };
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RenameTypeInternal`: `typ` (and its array type) renamed, an
    /// automatic array type in the way moved aside.
    pub fn rename_type(&self, x: &Transaction, typ: Oid, newname: &str) -> Result<CatalogSnapshot> {
        let t = self
            .typ(typ)
            .ok_or_else(|| crate::lookup_failed(typ))?
            .clone();
        let mut cur = CatalogSnapshot::new(self.db, self.rows.clone());
        let old = cur
            .typ_by_name(newname, t.typnamespace)
            .map(|o| (o.oid, o.typisdefined));
        if let Some((o, defined)) = old {
            let moved = if defined {
                cur.move_array_type_name(x, o, newname, t.typnamespace)?
            } else {
                None
            };
            match moved {
                Some(s) => {
                    cur = s;
                    x.command_counter_increment()?;
                }
                None => {
                    return Err(error!(
                        sqlstate::DUPLICATE_OBJECT,
                        "type \"%s\" already exists", newname
                    ));
                }
            }
        }
        let row: PgType =
            cur.update_catalog_row(x, PG_TYPE, typ, &vec![("typname", name(newname))])?;
        let mut rows = cur.rows.clone();
        {
            if let Some(r) = rows.typ.find_mut(typ) {
                *r = row;
            }
        };
        let mut cur = CatalogSnapshot::new(cur.db, rows);
        if t.typarray != 0 && Some(t.typarray) != old.map(|o| o.0) {
            x.command_counter_increment()?;
            let arr = cur.make_array_type_name(newname, t.typnamespace);
            cur = cur.rename_type(x, t.typarray, &arr)?;
        }
        Ok(cur)
    }

    /// `RenameConstraintById`.
    pub fn rename_constraint(
        &self,
        x: &Transaction,
        con: Oid,
        newname: &str,
    ) -> Result<CatalogSnapshot> {
        let row: crate::PgConstraint =
            self.update_catalog_row(x, PG_CONSTRAINT, con, &vec![("conname", name(newname))])?;
        let mut rows = self.rows.clone();
        {
            if let Some(r) = rows.constraint.find_mut(con) {
                *r = row;
            }
        };
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
