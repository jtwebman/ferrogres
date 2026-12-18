//! `CREATE TYPE name (INPUT = ..., ...)`: the catalog side of
//! typecmds.c `DefineType` (pg_type.c `TypeCreate`): the shell type
//! becomes the base type, and its array type is made. A child module of
//! `typecmds`, whose pg_type row helpers it uses.

use super::*;
use crate::opcmds::owner_dep;

/// A base type's resolved parameters.
#[derive(Clone, Debug)]
pub struct BaseTypeDef {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub len: i16,
    pub byval: bool,
    pub category: u8,
    pub preferred: bool,
    pub delimiter: u8,
    pub input: Oid,
    pub output: Oid,
    pub receive: Oid,
    pub send: Oid,
    pub typmodin: Oid,
    pub typmodout: Oid,
    pub analyze: Oid,
    pub subscript: Oid,
    pub elem: Oid,
    pub default: Option<String>,
    pub align: u8,
    pub storage: u8,
    pub collation: Oid,
}

fn set(vals: &mut Vals, k: &str, v: Option<Datum>) {
    if let Some(e) = vals.iter_mut().find(|e| e.0 == k) {
        e.1 = v;
    }
}

impl CatalogSnapshot {
    /// Fill in the shell type `shell` as the base type `d`, and make its
    /// array type. Returns the type's OID.
    pub fn create_base_type(
        &self,
        x: &Transaction,
        shell: Oid,
        d: &BaseTypeDef,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let array_oid = self.array_type_oid(x, &[shell])?;
        let spec = TypeSpec {
            oid: shell,
            name: d.name.clone(),
            namespace: d.namespace,
            owner: d.owner,
            len: d.len,
            byval: d.byval,
            typtype: b'b',
            category: d.category,
            relid: 0,
            subscript: d.subscript,
            elem: d.elem,
            array: array_oid,
            io: ["", "", "", ""],
            analyze: "",
            align: d.align,
            storage: d.storage,
        };
        let mut vals = self.type_row_vals(&spec, shell, true);
        set(&mut vals, "typispreferred", boolean(d.preferred));
        set(&mut vals, "typdelim", ch(d.delimiter));
        set(&mut vals, "typinput", oid(d.input));
        set(&mut vals, "typoutput", oid(d.output));
        set(&mut vals, "typreceive", oid(d.receive));
        set(&mut vals, "typsend", oid(d.send));
        set(&mut vals, "typmodin", oid(d.typmodin));
        set(&mut vals, "typmodout", oid(d.typmodout));
        set(&mut vals, "typanalyze", oid(d.analyze));
        set(&mut vals, "typcollation", oid(d.collation));
        set(
            &mut vals,
            "typdefault",
            d.default
                .as_deref()
                .map(|s| Datum::from_bytes(s.as_bytes())),
        );
        let (typacl, new_acl) =
            self.new_object_acl(crate::AclKind::Type, b'T', d.owner, d.namespace);
        set(&mut vals, "typacl", typacl);
        // the shell becomes the type: keep its OID, rebuild its dependencies
        let new: Vals = vals.into_iter().filter(|(k, _)| *k != "oid").collect();
        let row: PgType = self.update_catalog_row(x, PG_TYPE, shell, &new)?;
        // (an extension's membership of the shell stays)
        self.delete_where(x, PG_DEPEND, 7, |v| {
            v[0].as_ref().map(|d| d.as_oid()) == Some(PG_TYPE)
                && v[1].as_ref().map(|d| d.as_oid()) == Some(shell)
                && v[6].as_ref().map(|d| d.as_char()) != Some(b'e')
        })?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            v[0].as_ref().map(|d| d.as_oid()) == Some(self.db.oid)
                && v[1].as_ref().map(|d| d.as_oid()) == Some(PG_TYPE)
                && v[2].as_ref().map(|d| d.as_oid()) == Some(shell)
        })?;
        let me = (PG_TYPE, shell, 0);
        w.depend(me, (PG_NAMESPACE, d.namespace, 0), b'n')?;
        owner_dep(&w, PG_TYPE, shell, d.owner)?;
        self.record_new_acl(x, &mut rows, PG_TYPE, shell, d.owner, &new_acl)?;
        for p in [
            d.input,
            d.output,
            d.receive,
            d.send,
            d.typmodin,
            d.typmodout,
            d.analyze,
            d.subscript,
        ] {
            if p != 0 {
                w.depend(me, (PG_PROC, p, 0), b'n')?;
            }
        }
        if d.elem != 0 {
            w.depend(me, (PG_TYPE, d.elem, 0), b'n')?;
        }
        {
            if let Some(r) = rows.typ.find_mut(shell) {
                *r = row;
            }
        };

        // the array type: alignment int or double only
        let align = if d.align == b'd' { b'd' } else { b'i' };
        let arr = self.array_spec(
            self.make_array_type_name(&d.name, d.namespace),
            d.namespace,
            d.owner,
            shell,
            array_oid,
            align,
        );
        self.type_create(&w, &mut rows, &arr, false, true)?;
        let mut extra: Vals = vec![
            ("typdelim", ch(d.delimiter)),
            ("typcollation", oid(d.collation)),
        ];
        if d.typmodin != 0 {
            extra.push(("typmodin", oid(d.typmodin)));
            w.depend((PG_TYPE, array_oid, 0), (PG_PROC, d.typmodin, 0), b'n')?;
        }
        if d.typmodout != 0 {
            extra.push(("typmodout", oid(d.typmodout)));
            w.depend((PG_TYPE, array_oid, 0), (PG_PROC, d.typmodout, 0), b'n')?;
        }
        x.command_counter_increment()?; // the array row must be visible
        let arow: PgType = self.update_catalog_row(x, PG_TYPE, array_oid, &extra)?;
        {
            if let Some(r) = rows.typ.find_mut(array_oid) {
                *r = arow;
            }
        };
        Ok((shell, CatalogSnapshot::new(self.db, rows)))
    }
}

/// What `ALTER TYPE ... SET (...)` changes (`AlterTypeRecurseParams`).
#[derive(Clone, Debug, Default)]
pub struct TypeParams {
    pub storage: Option<u8>,
    pub receive: Option<Oid>,
    pub send: Option<Oid>,
    pub typmodin: Option<Oid>,
    pub typmodout: Option<Oid>,
    pub analyze: Option<Oid>,
    pub subscript: Option<Oid>,
}

impl CatalogSnapshot {
    /// `AlterTypeRecurse`: `typ`, its array type (typmod functions only)
    /// and the domains over it (storage, send and analyze only).
    pub fn alter_base_type(
        &self,
        x: &Transaction,
        typ: Oid,
        p: &TypeParams,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.alter_type_rec(x, &mut rows, typ, false, p.clone())?;
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    fn alter_type_rec(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        typ: Oid,
        implicit_array: bool,
        mut p: TypeParams,
    ) -> Result<()> {
        let mut vals: Vals = Vec::new();
        if let Some(s) = p.storage {
            vals.push(("typstorage", ch(s)));
        }
        for (col, v) in [
            ("typreceive", p.receive),
            ("typsend", p.send),
            ("typmodin", p.typmodin),
            ("typmodout", p.typmodout),
            ("typanalyze", p.analyze),
            ("typsubscript", p.subscript),
        ] {
            if let Some(v) = v {
                vals.push((col, oid(v)));
            }
        }
        let row: PgType = self.update_catalog_row(x, PG_TYPE, typ, &vals)?;
        // GenerateTypeDependencies (rebuild): the function dependencies again
        self.delete_where(x, PG_DEPEND, 6, |v| {
            let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            g(0) == PG_TYPE && g(1) == typ && g(3) == PG_PROC
        })?;
        let w = Writer { snap: self, x };
        let procs = if implicit_array {
            vec![row.typmodin, row.typmodout]
        } else {
            vec![
                row.typinput,
                row.typoutput,
                row.typreceive,
                row.typsend,
                row.typmodin,
                row.typmodout,
                row.typanalyze,
                row.typsubscript,
            ]
        };
        for f in procs.into_iter().filter(|&f| f != 0) {
            w.depend((PG_TYPE, typ, 0), (PG_PROC, f, 0), b'n')?;
        }
        let arr = row.typarray;
        {
            if let Some(r) = rows.typ.find_mut(typ) {
                *r = row;
            }
        };
        if !implicit_array && (p.typmodin.is_some() || p.typmodout.is_some()) && arr != 0 {
            let ap = TypeParams {
                typmodin: p.typmodin,
                typmodout: p.typmodout,
                ..Default::default()
            };
            self.alter_type_rec(x, rows, arr, true, ap)?;
        }
        p.receive = None;
        p.typmodin = None;
        p.typmodout = None;
        p.subscript = None;
        if p.storage.is_some() || p.send.is_some() || p.analyze.is_some() {
            let domains: Vec<Oid> = (self.rows.typ.iter())
                .filter(|t| t.typtype == b'd' && t.typbasetype == typ)
                .map(|t| t.oid)
                .collect();
            for d in domains {
                self.alter_type_rec(x, rows, d, false, p.clone())?;
            }
        }
        Ok(())
    }
}
