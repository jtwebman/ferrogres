//! CREATE TYPE and DROP TYPE: the catalog rows stock 19 writes for enum,
//! range (with their multirange and array types, constructor functions and
//! the cast to the multirange), shell and composite types, and ALTER TYPE
//! ... ADD VALUE / RENAME VALUE. Matches src/backend/commands/typecmds.c
//! (`DefineEnum`, `DefineRange`, `AlterEnum`), pg_type.c (`TypeShellMake`,
//! `TypeCreate`, `GenerateTypeDependencies`), pg_enum.c, pg_range.c and
//! pg_cast.c `CastCreate`. Validation and name lookup are the query crate's
//! job. Like `ddl`, no catalog index entries are written.

use crate::ddl::{
    NAMEDATALEN, PG_CLASS, PG_DEPEND, PG_NAMESPACE, PG_SHDEPEND, PG_TYPE, Vals, Writer, boolean,
    ch, clip, float4, int2, int4, name, oid,
};
use crate::proc_ddl::ProcDef;
use crate::{CatalogSnapshot, PgEnum, PgRange, PgType};
use errors::{Msg, Result, args, error, report, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

#[path = "basetype.rs"]
pub(crate) mod basetype;
#[path = "domain.rs"]
pub(crate) mod domain;

const PG_ENUM: Oid = 3501;
const PG_RANGE: Oid = 3541;
const PG_CAST: Oid = 2605;
const PG_PROC: Oid = 1255;
const PG_AUTHID: Oid = 1260;
const PG_ATTRDEF: Oid = 2604;
const PG_CONSTRAINT: Oid = 2606;
const TEXT_OID: Oid = 25;
const BOOTSTRAP_SUPERUSERID: Oid = 10;
const INTERNAL_LANGUAGE_ID: Oid = 12;

/// The columns of a new pg_type row (`TypeCreate`'s arguments).
#[derive(Clone, Debug)]
pub(crate) struct TypeSpec {
    /// 0: assign one.
    pub oid: Oid,
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub len: i16,
    pub byval: bool,
    pub typtype: u8,
    pub category: u8,
    pub relid: Oid,
    pub subscript: Oid,
    pub elem: Oid,
    pub array: Oid,
    /// `typinput`, `typoutput`, `typreceive`, `typsend` (by `prosrc`).
    pub io: [&'static str; 4],
    pub analyze: &'static str,
    pub align: u8,
    pub storage: u8,
}

impl CatalogSnapshot {
    fn internal_proc(&self, name: &str) -> Oid {
        if name.is_empty() {
            return 0;
        }
        self.procs_named(name)
            .find(|p| p.pronamespace == crate::PG_CATALOG_NAMESPACE)
            .map_or(0, |p| p.oid)
    }

    /// `makeArrayTypeName`.
    pub fn make_array_type_name(&self, typname: &str, nsp: Oid) -> String {
        let mut n = clip(&format!("_{typname}"), NAMEDATALEN - 1, self.encoding()).to_string();
        let mut pass = 0;
        while self.typ_by_name(&n, nsp).is_some() {
            pass += 1;
            n = crate::ddl::make_object_name("", typname, &pass.to_string(), self.encoding());
        }
        n
    }

    /// `moveArrayTypeName`: rename `typ` if it is a type's automatic array
    /// type so `typname` is free; `None` if it isn't one.
    pub fn move_array_type_name(
        &self,
        x: &Transaction,
        typ: Oid,
        typname: &str,
        ns: Oid,
    ) -> Result<Option<CatalogSnapshot>> {
        let Some(t) = self.typ(typ) else {
            return Ok(None);
        };
        let elem = self.element_type(typ);
        if elem == 0 || self.typ(elem).is_none_or(|e| e.typarray != typ) {
            return Ok(None);
        }
        let newname = self.make_array_type_name(typname, ns);
        let _ = t;
        let row =
            self.update_catalog_row::<PgType>(x, PG_TYPE, typ, &vec![("typname", name(&newname))])?;
        let mut rows = self.rows.clone();
        if let Some(r) = rows.typ.iter_mut().find(|r| r.oid == typ) {
            *r = row;
        }
        Ok(Some(CatalogSnapshot::new(self.db, rows)))
    }

    /// `makeMultirangeTypeName`.
    pub fn multirange_type_name(&self, rangename: &str, nsp: Oid) -> Result<String> {
        let mut buf = match rangename.find("range") {
            Some(i) => format!("{}multi{}", &rangename[..i], &rangename[i..]),
            None => format!(
                "{}_multirange",
                clip(rangename, NAMEDATALEN - 12, self.encoding())
            ),
        };
        buf = clip(&buf, NAMEDATALEN - 1, self.encoding()).to_string();
        if self.typ_by_name(&buf, nsp).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "type \"%s\" already exists", &buf
            )
            .detail(
                "Failed while creating a multirange type for type \"%s\".",
                args![rangename],
            )
            .hint(
                "You can manually specify a multirange type name using the \"multirange_type_name\" attribute.",
                args![],
            ));
        }
        Ok(buf)
    }

    /// A fresh pg_type OID not in `taken`.
    fn new_type_oid(&self, x: &Transaction, taken: &[Oid]) -> Result<Oid> {
        self.new_oid(x, |o| self.typ(o).is_some() || taken.contains(&o))
    }

    /// `TypeCreate`'s / `TypeShellMake`'s OID: pg_upgrade's in binary
    /// upgrade mode (pg_type.c), else a fresh one not in `taken`.
    pub(crate) fn type_oid(&self, x: &Transaction, taken: &[Oid]) -> Result<Oid> {
        let msg = "pg_type OID value not set when in binary upgrade mode";
        self.upgrade_type_oid(x, |b| &b.pg_type, msg, taken)
    }

    /// `AssignTypeArrayOid`.
    pub(crate) fn array_type_oid(&self, x: &Transaction, taken: &[Oid]) -> Result<Oid> {
        let msg = "pg_type array OID value not set when in binary upgrade mode";
        self.upgrade_type_oid(x, |b| &b.array_type, msg, taken)
    }

    // matches src/backend/commands/typecmds.c AssignTypeArrayOid etc.
    fn upgrade_type_oid(
        &self,
        x: &Transaction,
        f: fn(&storage::BinaryUpgrade) -> &std::cell::Cell<Oid>,
        msg: &'static str,
        taken: &[Oid],
    ) -> Result<Oid> {
        match crate::ddl::upgrade_next(x, f, msg)? {
            Some(o) => Ok(o),
            None => self.new_type_oid(x, taken),
        }
    }

    /// The full pg_type column list of `s`.
    fn type_row_vals(&self, s: &TypeSpec, oid_: Oid, defined: bool) -> Vals {
        vec![
            ("oid", oid(oid_)),
            ("typname", name(&s.name)),
            ("typnamespace", oid(s.namespace)),
            ("typowner", oid(s.owner)),
            ("typlen", int2(s.len)),
            ("typbyval", boolean(s.byval)),
            ("typtype", ch(s.typtype)),
            ("typcategory", ch(s.category)),
            ("typispreferred", boolean(false)),
            ("typisdefined", boolean(defined)),
            ("typdelim", ch(b',')),
            ("typrelid", oid(s.relid)),
            ("typsubscript", oid(s.subscript)),
            ("typelem", oid(s.elem)),
            ("typarray", oid(s.array)),
            ("typinput", oid(self.internal_proc(s.io[0]))),
            ("typoutput", oid(self.internal_proc(s.io[1]))),
            ("typreceive", oid(self.internal_proc(s.io[2]))),
            ("typsend", oid(self.internal_proc(s.io[3]))),
            ("typmodin", oid(0)),
            ("typmodout", oid(0)),
            ("typanalyze", oid(self.internal_proc(s.analyze))),
            ("typalign", ch(s.align)),
            ("typstorage", ch(s.storage)),
            ("typnotnull", boolean(false)),
            ("typbasetype", oid(0)),
            ("typtypmod", int4(-1)),
            ("typndims", int4(0)),
            ("typcollation", oid(0)),
            ("typdefaultbin", None),
            ("typdefault", None),
            ("typacl", None),
        ]
    }

    /// `TypeCreate` (+ `TypeShellMake` when `shell`): insert the row, or
    /// fill in the shell `s.oid` names, and record the dependencies
    /// (`GenerateTypeDependencies`). `implicit_array`: an array type made
    /// along with its element type.
    fn type_create(
        &self,
        w: &Writer,
        rows: &mut crate::Rows,
        s: &TypeSpec,
        shell: bool,
        implicit_array: bool,
    ) -> Result<Oid> {
        let dependent = implicit_array || s.typtype == b'm';
        let vals = self.type_row_vals(s, s.oid, !shell);
        let mut vals = vals;
        let mut new_acl = None;
        if !shell && !dependent {
            let (d, a) = self.new_object_acl(crate::AclKind::Type, b'T', s.owner, s.namespace);
            for (k, v) in vals.iter_mut().filter(|e| e.0 == "typacl") {
                let _ = k;
                *v = d.clone();
            }
            new_acl = a;
        }
        if shell {
            // TypeShellMake: a pseudo-type with the shell I/O functions
            for (k, v) in vals.iter_mut() {
                match *k {
                    "typlen" => *v = int2(4),
                    "typbyval" => *v = boolean(true),
                    "typtype" => *v = ch(b'p'),
                    "typcategory" => *v = ch(b'P'),
                    "typinput" => *v = oid(self.internal_proc("shell_in")),
                    "typoutput" => *v = oid(self.internal_proc("shell_out")),
                    "typreceive" | "typsend" | "typanalyze" | "typsubscript" => *v = oid(0),
                    "typalign" => *v = ch(b'i'),
                    "typstorage" => *v = ch(b'p'),
                    _ => {}
                }
            }
        }
        let existing = self
            .typ_by_name(&s.name, s.namespace)
            .filter(|t| !t.typisdefined && s.oid == t.oid)
            .map(|t| t.oid);
        let row: PgType = if let Some(t) = existing {
            // fill in the shell: keep its OID, rebuild its dependencies
            let new: Vals = vals.into_iter().filter(|(k, _)| *k != "oid").collect();
            let row = self.update_catalog_row(w.x, PG_TYPE, t, &new)?;
            self.delete_where(w.x, PG_DEPEND, 3, |v| {
                v[0].as_ref().map(|d| d.as_oid()) == Some(PG_TYPE)
                    && v[1].as_ref().map(|d| d.as_oid()) == Some(t)
            })?;
            self.delete_where(w.x, PG_SHDEPEND, 3, |v| {
                v[0].as_ref().map(|d| d.as_oid()) == Some(self.db.oid)
                    && v[1].as_ref().map(|d| d.as_oid()) == Some(PG_TYPE)
                    && v[2].as_ref().map(|d| d.as_oid()) == Some(t)
            })?;
            rows.typ.retain(|r| r.oid != t);
            row
        } else {
            w.insert_row::<PgType>(vals)?
        };
        let id = row.oid;
        rows.typ.push(row.clone());
        self.record_new_acl(w.x, rows, PG_TYPE, id, row.typowner, &new_acl)?;
        let me = (PG_TYPE, id, 0);
        if !dependent || row.typtype == b'm' {
            w.depend(me, (PG_NAMESPACE, row.typnamespace, 0), b'n')?;
        }
        if !dependent && !is_pinned_owner(row.typowner) {
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(PG_TYPE)),
                    ("objid", oid(id)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(row.typowner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        for p in [
            row.typinput,
            row.typoutput,
            row.typreceive,
            row.typsend,
            row.typmodin,
            row.typmodout,
            row.typanalyze,
            row.typsubscript,
        ] {
            if p != 0 {
                w.depend(me, (PG_PROC, p, 0), b'n')?;
            }
        }
        if row.typrelid != 0 {
            // a composite type's class depends on it; others the reverse
            if row.typtype == b'c' && self.rel(row.typrelid).is_none_or(|r| r.relkind == b'c') {
                // handled by the caller (the class may not exist yet)
            } else {
                w.depend(me, (PG_CLASS, row.typrelid, 0), b'i')?;
            }
        }
        if row.typelem != 0 {
            w.depend(
                me,
                (PG_TYPE, row.typelem, 0),
                if implicit_array { b'i' } else { b'n' },
            )?;
        }
        Ok(id)
    }

    /// The array type of `elem` (`DefineEnum`, `DefineRange`).
    fn array_spec(
        &self,
        name: String,
        ns: Oid,
        owner: Oid,
        elem: Oid,
        array_oid: Oid,
        align: u8,
    ) -> TypeSpec {
        TypeSpec {
            oid: array_oid,
            name,
            namespace: ns,
            owner,
            len: -1,
            byval: false,
            typtype: b'b',
            category: b'A',
            relid: 0,
            subscript: 0,
            elem,
            array: 0,
            io: ["array_in", "array_out", "array_recv", "array_send"],
            analyze: "array_typanalyze",
            align,
            storage: b'x',
        }
        .with_subscript(self)
    }

    /// `CatalogTupleUpdate` of the row of `relid` whose first column is
    /// `key`; returns the typed row (`PgType`, `PgEnum`, ...).
    pub(crate) fn update_catalog_row<R: crate::Row>(
        &self,
        x: &Transaction,
        relid: Oid,
        key: Oid,
        vals: &Vals,
    ) -> Result<R> {
        let desc = self.tuple_desc(relid);
        let loc = self.write_locator(x, relid)?;
        let snap = x.snapshot();
        for t in x.scan(loc, &snap)? {
            let t = t?;
            let mut values = t.deform(x.cluster(), self, &desc)?;
            if values[0].as_ref().map(|d| d.as_oid()) != Some(key) {
                continue;
            }
            for (n, v) in vals {
                let i = desc
                    .iter()
                    .position(|a| a.name == *n)
                    .expect("catalog column");
                values[i] = v.clone();
            }
            if self
                .tuple_update(x, relid, loc, t.tid, &desc, &values)?
                .is_err()
            {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "tuple concurrently updated"
                ));
            }
            let picked: Vec<Option<Datum>> = R::COLUMNS
                .iter()
                .map(|c| values[desc.iter().position(|a| a.name == *c).unwrap()].clone())
                .collect();
            return Ok(R::from_values(&picked).expect("row we just built"));
        }
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for catalog row %u", key
        ))
    }

    /// `TypeShellMake`: `CREATE TYPE name;`.
    pub fn create_shell_type(
        &self,
        x: &Transaction,
        typname: &str,
        ns: Oid,
        owner: Oid,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let id = self.type_oid(x, &[])?;
        let s = TypeSpec {
            oid: id,
            name: typname.into(),
            namespace: ns,
            owner,
            len: 4,
            byval: true,
            typtype: b'p',
            category: b'P',
            relid: 0,
            subscript: 0,
            elem: 0,
            array: 0,
            io: ["", "", "", ""],
            analyze: "",
            align: b'i',
            storage: b'p',
        };
        self.type_create(&w, &mut rows, &s, true, false)?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `DefineEnum`.
    pub fn create_enum(
        &self,
        x: &Transaction,
        typname: &str,
        ns: Oid,
        owner: Oid,
        labels: &[String],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let array_oid = self.array_type_oid(x, &[])?;
        let spec = TypeSpec {
            oid: 0,
            name: typname.into(),
            namespace: ns,
            owner,
            len: 4,
            byval: true,
            typtype: b'e',
            category: b'E',
            relid: 0,
            subscript: 0,
            elem: 0,
            array: array_oid,
            io: ["enum_in", "enum_out", "enum_recv", "enum_send"],
            analyze: "",
            align: b'i',
            storage: b'p',
        };
        let mut s = spec;
        s.oid = match self.typ_by_name(typname, ns).filter(|t| !t.typisdefined) {
            Some(shell) => shell.oid,
            None => self.type_oid(x, &[array_oid])?,
        };
        let id = self.type_create(&w, &mut rows, &s, false, false)?;
        // EnumValuesCreate: even OIDs, in increasing order
        let mut oids = Vec::new();
        for lab in labels {
            let o = loop {
                let o = self.new_oid(x, |o| self.enum_by_oid(o).is_some() || oids.contains(&o))?;
                if o & 1 == 0 {
                    break o;
                }
            };
            oids.push(o);
            let _ = lab;
        }
        oids.sort_unstable();
        for (i, lab) in labels.iter().enumerate() {
            if lab.len() > NAMEDATALEN - 1 {
                return Err(
                    error!(sqlstate::INVALID_NAME, "invalid enum label \"%s\"", lab).detail(
                        "Labels must be %d bytes or less.",
                        args![NAMEDATALEN as i32 - 1],
                    ),
                );
            }
            if labels[..i].contains(lab) {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "enum label \"%s\" used more than once", lab
                ));
            }
            rows.enums.push(w.insert_row::<PgEnum>(vec![
                ("oid", oid(oids[i])),
                ("enumtypid", oid(id)),
                ("enumsortorder", float4((i + 1) as f32)),
                ("enumlabel", name(lab)),
            ])?);
        }
        let arr = self.array_spec(
            self.make_array_type_name(typname, ns).to_string(),
            ns,
            owner,
            id,
            array_oid,
            b'i',
        );
        self.type_create(&w, &mut rows, &arr, false, true)?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AddEnumLabel`. `Ok(None)` if `skip_if_exists` and it exists.
    pub fn add_enum_label(
        &self,
        x: &Transaction,
        typ: Oid,
        newval: &str,
        neighbor: Option<&str>,
        after: bool,
        skip_if_exists: bool,
    ) -> Result<Option<CatalogSnapshot>> {
        if newval.len() > NAMEDATALEN - 1 {
            return Err(
                error!(sqlstate::INVALID_NAME, "invalid enum label \"%s\"", newval).detail(
                    "Labels must be %d bytes or less.",
                    args![NAMEDATALEN as i32 - 1],
                ),
            );
        }
        if self.enums_of(typ).any(|e| e.enumlabel == newval) {
            if skip_if_exists {
                return Ok(None);
            }
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "enum label \"%s\" already exists", newval
            ));
        }
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let mut existing: Vec<PgEnum> = self.enums_of(typ).cloned().collect();
        let order = |existing: &[PgEnum]| -> Result<Option<f32>> {
            Ok(match neighbor {
                None => Some(existing.last().map_or(1.0, |e| e.enumsortorder + 1.0)),
                Some(nb) => {
                    let i = existing
                        .iter()
                        .position(|e| e.enumlabel == nb)
                        .ok_or_else(|| {
                            error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "\"%s\" is not an existing enum label", nb
                            )
                        })?;
                    let this = existing[i].enumsortorder;
                    let other = if after {
                        i as isize + 1
                    } else {
                        i as isize - 1
                    };
                    if other < 0 {
                        Some(this - 1.0)
                    } else if other as usize >= existing.len() {
                        Some(this + 1.0)
                    } else {
                        let o = existing[other as usize].enumsortorder;
                        let mid = (this + o) / 2.0;
                        (mid != this && mid != o).then_some(mid)
                    }
                }
            })
        };
        let neworder = loop {
            if let Some(o) = order(&existing)? {
                break o;
            }
            // RenumberEnumType
            for (i, e) in existing.iter_mut().enumerate().rev() {
                let so = (i + 1) as f32;
                if e.enumsortorder != so {
                    e.enumsortorder = so;
                    self.update_catalog_row::<PgEnum>(
                        x,
                        PG_ENUM,
                        e.oid,
                        &vec![("enumsortorder", float4(so))],
                    )?;
                }
            }
            for e in &existing {
                if let Some(r) = rows.enums.iter_mut().find(|r| r.oid == e.oid) {
                    r.enumsortorder = e.enumsortorder;
                }
            }
        };
        // matches src/backend/catalog/pg_enum.c AddEnumLabel (binary upgrade)
        let msg = "pg_enum OID value not set when in binary upgrade mode";
        let upgrade = crate::ddl::upgrade_next(x, |b| &b.pg_enum, msg)?;
        if upgrade.is_some() && neighbor.is_some() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "ALTER TYPE ADD BEFORE/AFTER is incompatible with binary upgrade"
            ));
        }
        let newoid = upgrade.map_or_else(|| self.new_enum_oid(x, &existing, neworder), Ok)?;
        rows.enums.push(w.insert_row::<PgEnum>(vec![
            ("oid", oid(newoid)),
            ("enumtypid", oid(typ)),
            ("enumsortorder", float4(neworder)),
            ("enumlabel", name(newval)),
        ])?);
        Ok(Some(CatalogSnapshot::new(self.db, rows)))
    }

    /// `AddEnumLabel`'s new OID: even if it sorts in OID order among the
    /// even ones, else odd.
    fn new_enum_oid(&self, x: &Transaction, existing: &[PgEnum], neworder: f32) -> Result<Oid> {
        Ok(loop {
            let o = self.new_oid(x, |o| self.enum_by_oid(o).is_some())?;
            let sorts_ok = existing.iter().filter(|e| e.oid & 1 == 0).all(|e| {
                if e.enumsortorder < neworder {
                    e.oid < o
                } else {
                    e.oid > o
                }
            });
            if sorts_ok {
                if o & 1 == 0 {
                    break o;
                }
            } else if o & 1 == 1 {
                break o;
            }
        })
    }

    /// `RenameEnumLabel`.
    pub fn rename_enum_label(
        &self,
        x: &Transaction,
        typ: Oid,
        oldval: &str,
        newval: &str,
    ) -> Result<CatalogSnapshot> {
        if newval.len() > NAMEDATALEN - 1 {
            return Err(
                error!(sqlstate::INVALID_NAME, "invalid enum label \"%s\"", newval).detail(
                    "Labels must be %d bytes or less.",
                    args![NAMEDATALEN as i32 - 1],
                ),
            );
        }
        let old = self
            .enums_of(typ)
            .find(|e| e.enumlabel == oldval)
            .ok_or_else(|| {
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "\"%s\" is not an existing enum label", oldval
                )
            })?
            .oid;
        if self.enums_of(typ).any(|e| e.enumlabel == newval) {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "enum label \"%s\" already exists", newval
            ));
        }
        let row =
            self.update_catalog_row::<PgEnum>(x, PG_ENUM, old, &vec![("enumlabel", name(newval))])?;
        let mut rows = self.rows.clone();
        if let Some(r) = rows.enums.iter_mut().find(|r| r.oid == old) {
            *r = row;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `DefineRange`. `shell`: the shell type the name already has.
    pub fn create_range(&self, x: &Transaction, d: &RangeDef) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let st = self.typ(d.subtype).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for type %u", d.subtype
            )
        })?;
        let alignment = if st.typalign == b'd' { b'd' } else { b'i' };
        let (mr_name, mr_ns) = match &d.multirange_name {
            Some((n, ns)) => (n.clone(), *ns),
            None => (
                self.multirange_type_name(&d.name, d.namespace)?,
                d.namespace,
            ),
        };
        if mr_name == d.name && mr_ns == d.namespace {
            // stock gets this far and trips over pg_type's unique index
            let mut e = error!(
                sqlstate::UNIQUE_VIOLATION,
                "duplicate key value violates unique constraint \"%s\"",
                "pg_type_typname_nsp_index"
            )
            .detail(
                "Key (typname, typnamespace)=(%s, %u) already exists.",
                args![&d.name, d.namespace],
            );
            e.schema = Some("pg_catalog".into());
            e.table = Some("pg_type".into());
            e.constraint = Some("pg_type_typname_nsp_index".into());
            return Err(e);
        }
        let shell = self
            .typ_by_name(&d.name, d.namespace)
            .filter(|t| !t.typisdefined)
            .map(|t| t.oid);
        let mut taken = Vec::new();
        let range_array = self.array_type_oid(x, &taken)?;
        taken.push(range_array);
        let msg = "pg_type multirange OID value not set when in binary upgrade mode";
        let multi = self.upgrade_type_oid(x, |b| &b.mrng_type, msg, &taken)?;
        taken.push(multi);
        let msg = "pg_type multirange array OID value not set when in binary upgrade mode";
        let multi_array = self.upgrade_type_oid(x, |b| &b.mrng_array_type, msg, &taken)?;
        taken.push(multi_array);
        let range_oid_new = match shell {
            Some(o) => o,
            None => self.type_oid(x, &taken)?,
        };
        let range_spec = TypeSpec {
            oid: range_oid_new,
            name: d.name.clone(),
            namespace: d.namespace,
            owner: d.owner,
            len: -1,
            byval: false,
            typtype: b'r',
            category: b'R',
            relid: 0,
            subscript: 0,
            elem: 0,
            array: range_array,
            io: ["range_in", "range_out", "range_recv", "range_send"],
            analyze: "range_typanalyze",
            align: alignment,
            storage: b'x',
        };
        let rng = self.type_create(&w, &mut rows, &range_spec, false, false)?;
        let multi_spec = TypeSpec {
            oid: multi,
            name: mr_name.clone(),
            namespace: mr_ns,
            owner: d.owner,
            len: -1,
            byval: false,
            typtype: b'm',
            category: b'R',
            relid: 0,
            subscript: 0,
            elem: 0,
            array: multi_array,
            io: [
                "multirange_in",
                "multirange_out",
                "multirange_recv",
                "multirange_send",
            ],
            analyze: "multirange_typanalyze",
            align: alignment,
            storage: b'x',
        };
        self.type_create(&w, &mut rows, &multi_spec, false, false)?;
        let arr = self.array_spec(
            self.make_array_type_name(&d.name, d.namespace),
            d.namespace,
            d.owner,
            rng,
            range_array,
            alignment,
        );
        self.type_create(&w, &mut rows, &arr, false, true)?;
        let arr = self.array_spec(
            self.make_array_type_name(&mr_name, d.namespace),
            mr_ns,
            d.owner,
            multi,
            multi_array,
            alignment,
        );
        self.type_create(&w, &mut rows, &arr, false, true)?;
        let mut snap = CatalogSnapshot::new(self.db, rows);

        // makeRangeConstructors, makeMultirangeConstructors
        let cons = |name: &str,
                    rettype: Oid,
                    src: &str,
                    argtypes: Vec<Oid>,
                    strict: bool,
                    variadic: Option<Oid>|
         -> ProcDef {
            ProcDef {
                name: name.into(),
                namespace: d.namespace,
                owner: BOOTSTRAP_SUPERUSERID,
                lang: INTERNAL_LANGUAGE_ID,
                cost: 1.0,
                rows: 0.0,
                variadic: variadic.unwrap_or(0),
                support: 0,
                kind: b'f',
                secdef: false,
                leakproof: false,
                strict,
                retset: false,
                volatile: b'i',
                parallel: b's',
                rettype,
                allargtypes: variadic.map(|_| argtypes.clone()),
                argmodes: variadic.map(|_| vec![b'v']),
                argtypes,
                argnames: None,
                ndefaults: 0,
                argdefaults: None,
                trftypes: None,
                prosrc: src.into(),
                probin: None,
                sqlbody: None,
                config: None,
                expr_deps: vec![],
            }
        };
        let make = |snap: &mut CatalogSnapshot, p: ProcDef, dep_on: Oid| -> Result<Oid> {
            let (id, s2) = snap.create_proc(x, &p)?;
            Writer { snap: &s2, x }.depend((PG_PROC, id, 0), (PG_TYPE, dep_on, 0), b'i')?;
            *snap = s2;
            Ok(id)
        };
        let c2 = make(
            &mut snap,
            cons(
                &d.name,
                rng,
                "range_constructor2",
                vec![d.subtype, d.subtype],
                false,
                None,
            ),
            rng,
        )?;
        let c3 = make(
            &mut snap,
            cons(
                &d.name,
                rng,
                "range_constructor3",
                vec![d.subtype, d.subtype, TEXT_OID],
                false,
                None,
            ),
            rng,
        )?;
        let m0 = make(
            &mut snap,
            cons(
                &mr_name,
                multi,
                "multirange_constructor0",
                vec![],
                true,
                None,
            ),
            multi,
        )?;
        let m1 = make(
            &mut snap,
            cons(
                &mr_name,
                multi,
                "multirange_constructor1",
                vec![rng],
                true,
                None,
            ),
            multi,
        )?;
        let m2 = make(
            &mut snap,
            cons(
                &mr_name,
                multi,
                "multirange_constructor2",
                vec![range_array],
                true,
                Some(rng),
            ),
            multi,
        )?;
        // pg_proc.provariadic of the variadic constructor is the range type
        let _ = m2;

        // RangeCreate
        let w = Writer { snap: &snap, x };
        let mut rows = snap.rows.clone();
        rows.range.push(w.insert_row::<PgRange>(vec![
            ("rngtypid", oid(rng)),
            ("rngsubtype", oid(d.subtype)),
            ("rngmultitypid", oid(multi)),
            ("rngcollation", oid(d.collation)),
            ("rngsubopc", oid(d.subopclass)),
            ("rngconstruct2", oid(c2)),
            ("rngconstruct3", oid(c3)),
            ("rngmltconstruct0", oid(m0)),
            ("rngmltconstruct1", oid(m1)),
            ("rngmltconstruct2", oid(m2)),
            ("rngcanonical", oid(d.canonical)),
            ("rngsubdiff", oid(d.subdiff)),
        ])?);
        let me = (PG_TYPE, rng, 0);
        let mut deps = vec![(PG_TYPE, d.subtype, 0), (PG_OPCLASS, d.subopclass, 0)];
        if d.collation != 0 {
            deps.push((PG_COLLATION, d.collation, 0));
        }
        if d.canonical != 0 {
            deps.push((PG_PROC, d.canonical, 0));
        }
        if d.subdiff != 0 {
            deps.push((PG_PROC, d.subdiff, 0));
        }
        for r in deps {
            w.depend(me, r, b'n')?;
        }
        w.depend((PG_TYPE, multi, 0), me, b'i')?;
        // CastCreate(range, multirange, constructor1, explicit, function)
        let cast_oid = self.new_oid(x, |o| snap.rows.cast.iter().any(|c| c.oid == o))?;
        rows.cast.push(w.insert_row::<crate::PgCast>(vec![
            ("oid", oid(cast_oid)),
            ("castsource", oid(rng)),
            ("casttarget", oid(multi)),
            ("castfunc", oid(m1)),
            ("castcontext", ch(b'e')),
            ("castmethod", ch(b'f')),
        ])?);
        let cast = (PG_CAST, cast_oid, 0);
        w.depend(cast, (PG_TYPE, rng, 0), b'i')?;
        w.depend(cast, (PG_TYPE, multi, 0), b'i')?;
        w.depend(cast, (PG_PROC, m1, 0), b'i')?;
        Ok((rng, CatalogSnapshot::new(self.db, rows)))
    }
}

const PG_OPCLASS: Oid = 2616;
const PG_COLLATION: Oid = 3456;

fn is_pinned_owner(owner: Oid) -> bool {
    owner == BOOTSTRAP_SUPERUSERID
}

impl TypeSpec {
    fn with_subscript(mut self, s: &CatalogSnapshot) -> TypeSpec {
        if self.typtype == b'b' && self.category == b'A' {
            self.subscript = s.internal_proc("array_subscript_handler");
        }
        self
    }
}

/// `CREATE TYPE ... AS RANGE` parameters, resolved.
#[derive(Clone, Debug)]
pub struct RangeDef {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub subtype: Oid,
    pub subopclass: Oid,
    pub collation: Oid,
    pub canonical: Oid,
    pub subdiff: Oid,
    /// `multirange_type_name`, with its namespace.
    pub multirange_name: Option<(String, Oid)>,
}

// --- dropping --------------------------------------------------------------------

/// An object address: `(classid, objid, objsubid)`.
pub type ObjAddr = (Oid, Oid, i32);

/// What dropping some objects takes with it.
#[derive(Debug, Default)]
pub struct DropPlan {
    /// The objects to delete, in discovery order, each with the object that
    /// pulled it in and the dependency kind (`None`: a root).
    pub objects: Vec<(ObjAddr, Option<ObjAddr>, u8)>,
}

impl CatalogSnapshot {
    /// All pg_depend rows: `(object, referenced, deptype)`.
    pub fn all_deps(&self, x: &Transaction) -> Result<Vec<(ObjAddr, ObjAddr, u8)>> {
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(self.locator(x.cluster(), PG_DEPEND)?, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            let s = |i: usize| v[i].as_ref().map_or(0, |d| d.as_i32());
            out.push((
                (g(0), g(1), s(2)),
                (g(3), g(4), s(5)),
                v[6].as_ref().map_or(0, |d| d.as_char()),
            ));
        }
        Ok(out)
    }

    /// `findDependentObjects` for dropping `roots`: a depth-first walk of
    /// the dependents (latest pg_depend row first), so that `plan.objects`
    /// comes out in the order stock reports them (the reverse of its
    /// deletion order: the roots first). Automatic and internal dependents
    /// go along; so do normal ones, which are `blocked` (as
    /// `(dependent, referenced)`, in report order) unless `cascade`.
    /// Objects an internal dependency makes inseparable are pulled in with
    /// their owner (a multirange with its range, an array type with its
    /// element type).
    pub fn find_dependent_objects(
        &self,
        x: &Transaction,
        roots: &[ObjAddr],
        cascade: bool,
    ) -> Result<(DropPlan, Vec<(ObjAddr, ObjAddr)>)> {
        // The walk reads the rows referencing a visited object and the
        // visited object's own rows (for its internal owner): fetch those
        // through the pg_depend indexes, following dependents and owners,
        // instead of scanning the whole catalog. Heap order, as a scan.
        let loc = self.locator(x.cluster(), PG_DEPEND)?;
        let g = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let mut seen: std::collections::HashSet<(Oid, Oid)> =
            roots.iter().map(|r| (r.0, r.1)).collect();
        let mut todo: Vec<(Oid, Oid)> = seen.iter().copied().collect();
        let mut rows = std::collections::BTreeMap::new();
        while let Some(obj) = todo.pop() {
            let key = vec![obj.0, obj.1];
            for (cols, own) in [(&[4i16, 5][..], false), (&[1, 2][..], true)] {
                let hits =
                    self.select_via(x, loc, PG_DEPEND, 7, &[(cols, vec![key.clone()])], |v| {
                        if own {
                            (g(v, 0), g(v, 1)) == obj
                        } else {
                            (g(v, 3), g(v, 4)) == obj
                        }
                    })?;
                for (tid, v) in hits {
                    let next = if own {
                        (v[6].as_ref().map(|d| d.as_char()) == Some(b'i'))
                            .then(|| (g(&v, 3), g(&v, 4)))
                    } else {
                        Some((g(&v, 0), g(&v, 1)))
                    };
                    if let Some(n) = next
                        && seen.insert(n)
                    {
                        todo.push(n);
                    }
                    rows.insert(tid, v);
                }
            }
        }
        let deps: Vec<_> = rows
            .into_values()
            .map(|v| {
                let s = |i: usize| v[i].as_ref().map_or(0, |d| d.as_i32());
                (
                    (g(&v, 0), g(&v, 1), s(2)),
                    (g(&v, 3), g(&v, 4), s(5)),
                    v[6].as_ref().map_or(0, |d| d.as_char()),
                )
            })
            .collect();
        Ok(Self::find_dependent_objects_in(&deps, roots, cascade))
    }

    /// [`Self::find_dependent_objects`] over the given pg_depend rows
    /// (event triggers walk the rows from before the command).
    pub fn find_dependent_objects_in(
        deps: &[(ObjAddr, ObjAddr, u8)],
        roots: &[ObjAddr],
        cascade: bool,
    ) -> (DropPlan, Vec<(ObjAddr, ObjAddr)>) {
        struct Walk<'a> {
            deps: &'a [(ObjAddr, ObjAddr, u8)],
            roots: &'a [ObjAddr],
            /// Deletion order (dependents first): object, reached from, kind.
            done: Vec<(ObjAddr, Option<ObjAddr>, u8)>,
            stack: Vec<ObjAddr>,
            /// Roots that are internal parts of another object: `(root, owner)`.
            owners: Vec<(ObjAddr, ObjAddr)>,
        }
        impl Walk<'_> {
            fn has(&self, o: ObjAddr) -> bool {
                self.done.iter().any(|d| d.0 == o) || self.stack.contains(&o)
            }
            fn visit(&mut self, obj: ObjAddr, from: Option<ObjAddr>, kind: u8) {
                if self.has(obj) {
                    // dependency flags are ORed: an automatic or internal one
                    // (a CHECK constraint on a column has both that and a
                    // normal one) wins over a normal one
                    if kind != b'n'
                        && let Some(d) = self.done.iter_mut().find(|d| d.0 == obj && d.2 == b'n')
                    {
                        d.2 = kind;
                    }
                    return;
                }
                // part of another object: that one goes (or blocks) instead
                if let Some(&(_, owner, _)) = self.deps.iter().find(|d| d.0 == obj && d.2 == b'i')
                    && from != Some(owner)
                {
                    if self.roots.contains(&obj) {
                        // can't drop it alone: the caller reports the owner
                        if !self.roots.contains(&owner) {
                            self.owners.push((obj, owner));
                            return;
                        }
                    } else if !self.has(owner) {
                        self.visit(owner, from, kind);
                        return;
                    }
                }
                self.stack.push(obj);
                let mut kids: Vec<(ObjAddr, u8)> = self
                    .deps
                    .iter()
                    .rev()
                    .filter(|&&(_, refd, _)| {
                        refd == obj || (obj.2 == 0 && refd.0 == obj.0 && refd.1 == obj.1)
                    })
                    .map(|&(dep, _, ty)| (dep, ty))
                    .collect();
                // object_address_comparator: OID descending, then catalog,
                // then sub-ID (unsigned)
                kids.sort_by(|a, b| {
                    (b.0.1.cmp(&a.0.1))
                        .then(a.0.0.cmp(&b.0.0))
                        .then((a.0.2 as u32).cmp(&(b.0.2 as u32)))
                });
                for (dep, ty) in kids {
                    self.visit(dep, Some(obj), ty);
                }
                self.stack.pop();
                self.done.push((obj, from, kind));
            }
        }
        let mut w = Walk {
            deps,
            roots,
            done: Vec::new(),
            stack: Vec::new(),
            owners: Vec::new(),
        };
        for &r in roots {
            w.visit(r, None, 0);
        }
        let mut plan = DropPlan {
            objects: w.done.into_iter().rev().collect(),
        };
        // an owner pulled in by an internal root (reported as 'I')
        for (obj, owner) in w.owners {
            if !plan.objects.iter().any(|p| p.0 == owner) {
                plan.objects.push((owner, Some(obj), b'I'));
            }
        }
        let blocked = if cascade {
            Vec::new()
        } else {
            (plan.objects.iter())
                .filter(|p| p.2 == b'n')
                .filter_map(|p| Some((p.0, p.1?)))
                .collect()
        };
        (plan, blocked)
    }

    /// `performDeletion` of the objects in `plan` that are types, composite
    /// type relations, functions, casts and columns of tables (dropped as
    /// columns), with their pg_depend rows. Other classes are an error.
    pub fn drop_type_objects(&self, x: &Transaction, plan: &DropPlan) -> Result<CatalogSnapshot> {
        // The classes below are handled further down; with only those in
        // the plan the chain would rebuild the snapshot for nothing.
        let plain = plan.objects.iter().all(|p| {
            matches!(
                p.0.0,
                PG_CLASS
                    | PG_TYPE
                    | PG_PROC
                    | PG_CAST
                    | PG_CONSTRAINT
                    | PG_ATTRDEF
                    | crate::PG_TRIGGER
                    | crate::PG_POLICY
                    | 2618
                    | 2615
                    | crate::PG_EXTENSION
            )
        });
        let mut snap = if plain {
            CatalogSnapshot::new(self.db, self.rows.clone())
        } else {
            (self
                .drop_op_objects(x, plan)?
                .drop_ts_objects(x, plan)?
                .drop_statext_objects(x, plan)?)
            .drop_collation_objects(x, plan)?
            .drop_conversion_objects(x, plan)?
            .drop_transform_objects(x, plan)?
            .drop_foreign_objects(x, plan)?
            .drop_event_trigger_objects(x, plan)?
            .drop_misc_objects(x, plan)?
            .drop_default_acl_objects(x, plan)?
            .drop_publication_objects(x, plan)?
        };
        x.command_counter_increment()?;
        let ids = |class: Oid| -> Vec<Oid> {
            plan.objects
                .iter()
                .filter(|p| p.0.0 == class && p.0.2 == 0)
                .map(|p| p.0.1)
                .collect()
        };
        // triggers (and constraint triggers' constraints) before their
        // tables, columns and functions
        let trigs: Vec<Oid> = ids(crate::PG_TRIGGER)
            .into_iter()
            .filter(|t| snap.trigger(*t).is_some())
            .collect();
        if !trigs.is_empty() {
            let mut rows = snap.rows.clone();
            snap.delete_triggers(x, &mut rows, &trigs, &ids(PG_CONSTRAINT))?;
            snap = CatalogSnapshot::new(snap.db, rows);
            x.command_counter_increment()?;
        }
        // rules other than a dropped view's (RemoveRewriteRuleById)
        let rules: Vec<Oid> = (ids(2618).into_iter())
            .filter(|r| {
                (snap.rows.rewrite.iter())
                    .any(|w| w.oid == *r && !ids(PG_CLASS).contains(&w.ev_class))
            })
            .collect();
        if !rules.is_empty() {
            snap = snap.drop_rules(x, &rules)?;
            x.command_counter_increment()?;
        }
        // policies first, also dropped tables' (RemovePolicyById): one may
        // use a view that uses its table
        let pols: Vec<Oid> = (ids(crate::PG_POLICY).into_iter())
            .filter(|p| snap.rows.policy.iter().any(|w| w.oid == *p))
            .collect();
        if !pols.is_empty() {
            snap = snap.drop_policies(x, &pols)?;
            x.command_counter_increment()?;
        }
        for p in &plan.objects {
            if !matches!(
                p.0.0,
                PG_TYPE
                    | PG_CLASS
                    | PG_PROC
                    | PG_CAST
                    | PG_CONSTRAINT
                    | PG_ATTRDEF
                    | crate::PG_OPERATOR
                    | crate::PG_OPCLASS
                    | crate::PG_OPFAMILY
                    | crate::PG_AMOP
                    | crate::PG_AMPROC
                    | crate::PG_TS_DICT
                    | crate::PG_TS_PARSER
                    | crate::PG_TS_CONFIG
                    | crate::PG_TS_TEMPLATE
                    | crate::PG_COLLATION
                    | crate::PG_CONVERSION
                    | crate::PG_TRANSFORM
                    | 2618 // pg_rewrite
                    | crate::PG_TRIGGER
                    | crate::PG_POLICY
                    | crate::PG_STATISTIC_EXT
                    | 2615 // pg_namespace
                    | crate::PG_EXTENSION
                    | crate::PG_FOREIGN_DATA_WRAPPER
                    | crate::PG_FOREIGN_SERVER
                    | crate::PG_USER_MAPPING
                    | crate::PG_EVENT_TRIGGER
                    | crate::PG_DEFAULT_ACL
                    | crate::PG_PUBLICATION
                    | crate::PG_PUBLICATION_REL
                    | crate::PG_PUBLICATION_NAMESPACE
                    | crate::PG_SUBSCRIPTION
                    | crate::PG_AM
                    | crate::PG_LANGUAGE
            ) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "dropping dependent objects in catalog %u is not supported yet", p.0.0
                ));
            }
        }
        // foreign keys between tables go before the tables (one on a kept
        // table is dropped alone)
        let fks: Vec<Oid> = ids(PG_CONSTRAINT)
            .into_iter()
            .filter(|c| {
                snap.constraint(*c)
                    .is_some_and(|k| k.contype == b'f' && k.conrelid != k.confrelid)
            })
            .collect();
        for f in fks {
            snap = snap.drop_constraint(x, f)?;
            x.command_counter_increment()?;
        }
        let types = ids(PG_TYPE);
        let procs = ids(PG_PROC);
        let casts = ids(PG_CAST);
        let rels = ids(PG_CLASS);
        let mut cur = snap;
        // dependents first: a table or view that something else still
        // needs is retried after the rest
        // defaults that used a dropped object go (RemoveAttrDefaultById)
        for d in ids(PG_ATTRDEF) {
            if let Some(a) = cur.rows.attrdef.iter().find(|a| a.oid == d).cloned()
                && cur.rel(a.adrelid).is_some()
            {
                cur = cur.set_default(x, a.adrelid, a.adnum, None)?;
                x.command_counter_increment()?;
            }
        }
        // a type that goes too (a domain over a temp table's array type,
        // dropped with pg_temp at session end) doesn't hold its table back
        let in_plan = |c: Oid, id: Oid| plan.objects.iter().any(|p| p.0 == (c, id, 0));
        let oid_at = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let dropped = cur.delete_where_via(
            x,
            PG_DEPEND,
            7,
            &[(&[1, 2], types.iter().map(|&t| vec![PG_TYPE, t]).collect())],
            |v| {
                oid_at(v, 0) == PG_TYPE
                    && types.contains(&oid_at(v, 1))
                    && v[6].as_ref().is_some_and(|d| d.as_char() == b'n')
                    && in_plan(oid_at(v, 3), oid_at(v, 4))
            },
        )?;
        if !dropped.is_empty() {
            x.command_counter_increment()?;
        }
        let mut pending = rels.clone();
        while !pending.is_empty() {
            let mut left = Vec::new();
            let mut last_err = None;
            for &r in &pending {
                if cur.rel(r).is_some_and(|c| c.relkind == b'c') {
                    cur = cur.drop_composite_class(x, r)?;
                } else if cur.rel(r).is_some_and(|c| matches!(c.relkind, b'i' | b'I')) {
                    // an index that depended on a dropped object (a
                    // collation); one whose table or column also goes is
                    // dropped with it
                    let table = cur.index(r).map(|i| i.indrelid);
                    if !plan
                        .objects
                        .iter()
                        .any(|p| Some(p.0.1) == table && p.0.0 == PG_CLASS)
                    {
                        cur = cur.drop_index(x, r)?;
                    }
                } else if cur
                    .rel(r)
                    .is_some_and(|c| matches!(c.relkind, b'r' | b'v' | b'm' | b'S' | b'f' | b'p'))
                {
                    // (TOAST tables and indexes go with their table)
                    match cur.drop_table(x, r) {
                        Ok(c) => cur = c,
                        Err(e) if e.code == sqlstate::DEPENDENT_OBJECTS_STILL_EXIST => {
                            last_err = Some(e);
                            left.push(r);
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                }
                x.command_counter_increment()?;
            }
            if left.len() == pending.len() {
                // a function with a dropped relation's row type (SETOF view)
                // goes first (stock deletes dependents before what they use)
                let mut any = false;
                // views that use each other: drop one, the rest follow
                if let Some(&r) = pending
                    .iter()
                    .find(|&&r| cur.rel(r).is_some_and(|c| c.relkind == b'v'))
                    && let Ok(c) = cur.drop_table_with(x, r, &pending)
                {
                    cur = c;
                    x.command_counter_increment()?;
                    any = true;
                    left.retain(|&l| l != r);
                }
                for &p in &procs {
                    if any {
                        break;
                    }
                    if cur.proc(p).is_some() {
                        cur = cur.drop_proc(x, p)?;
                        x.command_counter_increment()?;
                        any = true;
                    }
                }
                if !any {
                    return Err(last_err.unwrap());
                }
            }
            pending = left;
        }
        // columns (after views that use them)
        for p in plan
            .objects
            .iter()
            .filter(|p| p.0.0 == PG_CLASS && p.0.2 > 0)
        {
            if ids(PG_CLASS).contains(&p.0.1) {
                continue; // the whole table goes anyway
            }
            cur = cur.drop_column(x, p.0.1, p.0.2 as i16)?;
            x.command_counter_increment()?;
        }
        for &p in &procs {
            if cur.proc(p).is_some() {
                cur = cur.drop_proc(x, p)?;
                x.command_counter_increment()?;
            }
        }
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let by = |l: &[Oid]| -> Vec<Vec<Oid>> { l.iter().map(|&i| vec![i]).collect() };
        cur.delete_where_via(x, PG_CAST, 1, &[(&[1], by(&casts))], |v| {
            casts.contains(&o(v, 0))
        })?;
        cur.delete_where_via(x, PG_ENUM, 2, &[(&[2], by(&types))], |v| {
            types.contains(&o(v, 1))
        })?;
        cur.delete_where_via(x, PG_RANGE, 1, &[(&[1], by(&types))], |v| {
            types.contains(&o(v, 0))
        })?;
        let domcons: Vec<Oid> = (cur.rows.constraint.iter())
            .filter(|c| {
                c.contypid != 0
                    && (types.contains(&c.contypid) || ids(PG_CONSTRAINT).contains(&c.oid))
            })
            .map(|c| c.oid)
            .collect();
        cur.delete_where_via(x, PG_CONSTRAINT, 1, &[(&[1], by(&domcons))], |v| {
            domcons.contains(&o(v, 0))
        })?;
        cur.delete_where_via(x, PG_TYPE, 1, &[(&[1], by(&types))], |v| {
            types.contains(&o(v, 0))
        })?;
        let doomed: Vec<(Oid, Oid)> = plan
            .objects
            .iter()
            .filter(|p| p.0.2 == 0)
            .map(|p| (p.0.0, p.0.1))
            .collect();
        let pairs = |swap: bool| -> Vec<Vec<Oid>> {
            (doomed.iter())
                .map(|&(c, i)| if swap { vec![i, c] } else { vec![c, i] })
                .collect()
        };
        cur.delete_where_via(
            x,
            PG_DEPEND,
            5,
            &[(&[1, 2], pairs(false)), (&[4, 5], pairs(false))],
            |v| doomed.contains(&(o(v, 0), o(v, 1))) || doomed.contains(&(o(v, 3), o(v, 4))),
        )?;
        let sh = (doomed.iter())
            .map(|&(c, i)| vec![cur.db.oid, c, i])
            .collect();
        cur.delete_where_via(x, PG_SHDEPEND, 3, &[(&[1, 2, 3], sh)], |v| {
            o(v, 0) == cur.db.oid && doomed.contains(&(o(v, 1), o(v, 2)))
        })?;
        cur.delete_where_via(
            x,
            crate::ddl::PG_DESCRIPTION,
            2,
            &[(&[1, 2], pairs(true))],
            |v| doomed.contains(&(o(v, 1), o(v, 0))),
        )?;
        cur.delete_seclabels_of(x, &doomed)?;
        cur.delete_init_privs(x, &doomed)?;
        for n in ids(2615) {
            cur = cur.drop_schema_row(x, n)?;
        }
        cur.delete_extension_rows(x, &ids(crate::PG_EXTENSION))?;
        let mut rows = cur.rows.clone();
        rows.typ.retain(|t| !types.contains(&t.oid));
        rows.constraint.retain(|c| !domcons.contains(&c.oid));
        rows.enums.retain(|e| !types.contains(&e.enumtypid));
        rows.range.retain(|r| !types.contains(&r.rngtypid));
        rows.cast.retain(|c| !casts.contains(&c.oid));
        rows.extension.retain(|e| {
            !plan
                .objects
                .iter()
                .any(|p| p.0 == (crate::PG_EXTENSION, e.oid, 0))
        });
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The pg_class and pg_attribute rows of a composite type (it has no
    /// storage); its pg_type rows go with `drop_type_objects`.
    fn drop_composite_class(&self, x: &Transaction, relid: Oid) -> Result<CatalogSnapshot> {
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_CLASS, 1, |v| o(v, 0) == relid)?;
        self.delete_where(x, crate::ddl::PG_ATTRIBUTE, 1, |v| o(v, 0) == relid)?;
        let mut rows = self.rows.clone();
        rows.class.retain(|c| c.oid != relid);
        rows.attribute.retain(|a| a.attrelid != relid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

#[allow(unused_imports)]
use {Msg as _, report as _};
