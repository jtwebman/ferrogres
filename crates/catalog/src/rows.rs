//! One typed struct per catalog row, holding the columns we use. Field names
//! are the upstream column names (src/include/catalog/pg_*.h); the loader
//! finds each by name in the catalog's tuple descriptor, so order here
//! doesn't matter. Columns that may be TOASTed (ACLs, options, node trees
//! other than `adbin`, `prosqlbody`) are left out: deforming stops at the
//! last column a struct names.

use storage::Oid;
use types::Datum;

/// A catalog row type: its `pg_class.oid` and the columns it reads.
pub trait Row: Sized {
    const RELID: Oid;
    const COLUMNS: &'static [&'static str];
    /// Build from values in `COLUMNS` order. `Err` names the column that
    /// was NULL (or malformed) but shouldn't be.
    fn from_values(v: &[Option<Datum>]) -> Result<Self, &'static str>;
    /// The row version's `xmin`, for rows that keep it.
    fn set_xmin(&mut self, _xmin: u32) {}
}

/// A column value as a Rust type. `None` = NULL or malformed.
pub trait FromDatum: Sized {
    fn from_datum(d: Option<&Datum>) -> Option<Self>;
}

impl<T: FromDatum> FromDatum for Option<T> {
    fn from_datum(d: Option<&Datum>) -> Option<Self> {
        match d {
            None => Some(None),
            Some(_) => T::from_datum(d).map(Some),
        }
    }
}

macro_rules! scalar {
    ($($t:ty => $as:ident),*) => {$(
        impl FromDatum for $t {
            fn from_datum(d: Option<&Datum>) -> Option<$t> {
                match d? { Datum::ByVal(_) => Some(d?.$as()), _ => None }
            }
        }
    )*};
}
// u32 covers oid, regproc, xid; u8 is "char".
scalar!(bool => as_bool, u8 => as_char, i16 => as_i16, i32 => as_i32, i64 => as_i64, u32 => as_oid, f32 => as_f32);

/// `name` (NUL-padded to 64 bytes) or `text`.
impl FromDatum for String {
    fn from_datum(d: Option<&Datum>) -> Option<String> {
        let b = d?.as_arc()?;
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        Some(String::from_utf8_lossy(&b[..end]).into_owned())
    }
}

impl FromDatum for Datum {
    fn from_datum(d: Option<&Datum>) -> Option<Datum> {
        d.cloned()
    }
}

/// Array element types: `typlen` and `typalign`.
pub trait Elem: FromDatum {
    const LEN: i16;
    const ALIGN: u8;
}
impl Elem for u32 {
    const LEN: i16 = 4;
    const ALIGN: u8 = b'i';
}
impl Elem for i16 {
    const LEN: i16 = 2;
    const ALIGN: u8 = b's';
}
impl Elem for u8 {
    const LEN: i16 = 1;
    const ALIGN: u8 = b'c';
}
/// `text[]`.
impl Elem for String {
    const LEN: i16 = -1;
    const ALIGN: u8 = b'i';
}

/// 1-D arrays without NULLs (`oidvector`, `int2vector`, `oid[]`, `int2[]`, `text[]`,
/// `"char"[]`).
impl<T: Elem> FromDatum for Vec<T> {
    fn from_datum(d: Option<&Datum>) -> Option<Vec<T>> {
        let b = d?.as_arc()?;
        array_elems(b, T::LEN, T::ALIGN)?
            .iter()
            .map(|e| T::from_datum(e.as_ref()))
            .collect()
    }
}

/// The elements of an array value (`Datum::ByRef` bytes, i.e. without the
/// varlena header), flattened. `None` if malformed. Matches the layout in
/// src/include/utils/array.h: `ndim`, `dataoffset` (0 = no null bitmap),
/// `elemtype`, `dims[ndim]`, `lbounds[ndim]`, null bitmap, then the data at
/// `ARR_DATA_OFFSET`, each element aligned to `align`. Offsets in the header
/// count from the 4-byte varlena header we no longer have.
pub fn array_elems(b: &[u8], len: i16, align: u8) -> Option<Vec<Option<Datum>>> {
    const HDR: usize = 4; // the varlena header the offsets include
    let word = |off: usize| -> Option<i32> {
        Some(i32::from_le_bytes(
            b.get(off - HDR..off - HDR + 4)?.try_into().ok()?,
        ))
    };
    let ndim = usize::try_from(word(4)?).ok()?;
    let dataoffset = usize::try_from(word(8)?).ok()?;
    if ndim > 6 {
        return None; // MAXDIM
    }
    let mut n: usize = if ndim == 0 { 0 } else { 1 };
    for i in 0..ndim {
        n = n.checked_mul(usize::try_from(word(16 + 4 * i)?).ok()?)?;
    }
    let bitmap = 16 + 8 * ndim;
    let mut off = if dataoffset != 0 {
        dataoffset
    } else {
        bitmap.next_multiple_of(8)
    };
    let a = match align {
        b's' => 2,
        b'i' => 4,
        b'd' => 8,
        _ => 1,
    };
    let mut out = Vec::with_capacity(n.min(b.len()));
    for i in 0..n {
        if dataoffset != 0 && b.get(bitmap - HDR + i / 8)? & (1 << (i % 8)) == 0 {
            out.push(None);
            continue;
        }
        off = off.next_multiple_of(a);
        let rest = b.get(off - HDR..)?;
        let (d, size) = match len {
            1 | 2 | 4 | 8 => {
                let mut w = [0u8; 8];
                w[..len as usize].copy_from_slice(rest.get(..len as usize)?);
                (Datum::ByVal(u64::from_le_bytes(w)), len as usize)
            }
            -1 => {
                let (p, size) = types::varlena::decode(rest).ok()?;
                (Datum::from_bytes(p), size)
            }
            _ if len > 0 => (Datum::from_bytes(rest.get(..len as usize)?), len as usize),
            _ => return None,
        };
        off += size;
        out.push(Some(d));
    }
    Some(out)
}

/// A 1-D array without NULLs, laid out as `construct_md_array` does (and
/// `buildint2vector`/`buildoidvector` for `lbound = 0`): elements aligned,
/// varlena elements with 4-byte headers. Returns the bytes without the
/// varlena header (see [`array_elems`]).
pub fn make_array(elemtype: Oid, lbound: i32, elems: &[Datum], len: i16, align: u8) -> Datum {
    let a = match align {
        b's' => 2,
        b'i' => 4,
        b'd' => 8,
        _ => 1,
    };
    let mut v = vec![0u8; 4]; // stand-in for the varlena header
    for w in [1, 0, elemtype as i32, elems.len() as i32, lbound] {
        v.extend(w.to_le_bytes()); // ndim, dataoffset, elemtype, dims, lbound
    }
    v.resize(24, 0); // ARR_OVERHEAD_NONULLS(1)
    for e in elems {
        v.resize(v.len().next_multiple_of(a), 0);
        match (len, e) {
            (-1, _) => {
                let b = e.as_bytes();
                v.extend((((b.len() + 4) as u32) << 2).to_le_bytes());
                v.extend_from_slice(b);
            }
            (_, Datum::ByVal(w)) => v.extend_from_slice(&w.to_le_bytes()[..len as usize]),
            (_, d) => v.extend_from_slice(d.as_bytes()),
        }
        v.resize(v.len().next_multiple_of(a), 0);
    }
    Datum::from_bytes(&v[4..])
}

macro_rules! catalog_row {
    ($(#[$m:meta])* $name:ident = $relid:expr; { $($f:ident: $t:ty),* $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq)]
        pub struct $name { $(pub $f: $t),* }
        impl Row for $name {
            const RELID: Oid = $relid;
            const COLUMNS: &'static [&'static str] = &[$(stringify!($f)),*];
            fn from_values(v: &[Option<Datum>]) -> Result<Self, &'static str> {
                let mut it = v.iter();
                Ok($name {$(
                    $f: FromDatum::from_datum(it.next().and_then(|d| d.as_ref()))
                        .ok_or(stringify!($f))?
                ),*})
            }
        }
    };
}

catalog_row!(/// `pg_database` (shared).
PgDatabase = 1262; {
    oid: Oid, datname: String, datdba: Oid, encoding: i32, datlocprovider: u8,
    datistemplate: bool, datallowconn: bool, dathasloginevt: bool, datconnlimit: i32,
    datfrozenxid: u32, datminmxid: u32, dattablespace: Oid, datcollate: String,
    datctype: String, datlocale: Option<String>, daticurules: Option<String>,
    datcollversion: Option<String>,
});

catalog_row!(/// `pg_tablespace` (shared).
PgTablespace = 1213; { oid: Oid, spcname: String, spcowner: Oid });

catalog_row!(/// `pg_db_role_setting` (shared): `ALTER DATABASE/ROLE ... SET`.
PgDbRoleSetting = 2964; { setdatabase: Oid, setrole: Oid, setconfig: Option<Vec<String>> });

catalog_row!(/// `pg_parameter_acl` (shared); the ACL is in `Rows::acls`.
PgParameterAcl = 6243; { oid: Oid, parname: String });

catalog_row!(/// `pg_authid` (shared). `rolvaliduntil` is microseconds since 2000-01-01.
PgAuthid = 1260; {
    oid: Oid, rolname: String, rolsuper: bool, rolinherit: bool, rolcreaterole: bool,
    rolcreatedb: bool, rolcanlogin: bool, rolreplication: bool, rolbypassrls: bool,
    rolconnlimit: i32, rolpassword: Option<String>, rolvaliduntil: Option<i64>,
});

catalog_row!(/// `pg_auth_members` (shared).
PgAuthMembers = 1261; {
    oid: Oid, roleid: Oid, member: Oid, grantor: Oid, admin_option: bool,
    inherit_option: bool, set_option: bool,
});

catalog_row!(/// `pg_namespace`.
PgNamespace = 2615; { oid: Oid, nspname: String, nspowner: Oid });

catalog_row!(/// `pg_class`.
PgClass = 1259; {
    oid: Oid, relname: String, relnamespace: Oid, reltype: Oid, reloftype: Oid,
    relowner: Oid, relam: Oid, relfilenode: Oid, reltablespace: Oid, relpages: i32,
    reltuples: f32, relallvisible: i32, relallfrozen: i32, reltoastrelid: Oid,
    relhasindex: bool, relisshared: bool, relpersistence: u8, relkind: u8,
    relnatts: i16, relchecks: i16, relhasrules: bool, relhastriggers: bool,
    relhassubclass: bool, relrowsecurity: bool, relforcerowsecurity: bool,
    relispopulated: bool, relreplident: u8, relispartition: bool, relrewrite: Oid,
    relfrozenxid: u32, relminmxid: u32, reloptions: Option<Vec<String>>,
    relpartbound: Option<String>,
});

catalog_row!(/// `pg_attribute`. `attmissingval` is the raw one-element array; see
/// [`PgAttribute::missing_value`].
PgAttribute = 1249; {
    attrelid: Oid, attname: String, atttypid: Oid, attlen: i16, attnum: i16,
    atttypmod: i32, attndims: i16, attbyval: bool, attalign: u8, attstorage: u8,
    attcompression: u8, attnotnull: bool, atthasdef: bool, atthasmissing: bool,
    attidentity: u8, attgenerated: u8, attisdropped: bool, attislocal: bool,
    attinhcount: i16, attcollation: Oid, attoptions: Option<Vec<String>>,
    attmissingval: Option<Datum>, attstattarget: Option<i16>,
    attfdwoptions: Option<Vec<String>>,
});

impl PgAttribute {
    /// The value to use when a tuple is shorter than this column
    /// (`atthasmissing`), else `None` (NULL). Matches heaptuple.c
    /// `getmissingattr`.
    pub fn missing_value(&self) -> Option<Datum> {
        if !self.atthasmissing {
            return None;
        }
        let b = self.attmissingval.as_ref()?.as_arc()?;
        array_elems(b, self.attlen, self.attalign)?
            .into_iter()
            .next()
            .flatten()
    }

    /// The storage descriptor entry for deforming.
    pub fn attr(&self) -> storage::Attr {
        storage::Attr {
            name: self.attname.clone(),
            typid: self.atttypid,
            len: self.attlen,
            byval: self.attbyval,
            align: self.attalign,
            storage: self.attstorage,
        }
    }
}

catalog_row!(/// `pg_type`. `typdefaultbin` is `nodeToString` text (domains only).
PgType = 1247; {
    oid: Oid, typname: String, typnamespace: Oid, typowner: Oid, typlen: i16,
    typbyval: bool, typtype: u8, typcategory: u8, typispreferred: bool,
    typisdefined: bool, typdelim: u8, typrelid: Oid, typsubscript: Oid, typelem: Oid,
    typarray: Oid, typinput: Oid, typoutput: Oid, typreceive: Oid, typsend: Oid,
    typmodin: Oid, typmodout: Oid, typanalyze: Oid, typalign: u8, typstorage: u8,
    typnotnull: bool, typbasetype: Oid, typtypmod: i32, typndims: i32, typcollation: Oid,
    typdefaultbin: Option<String>, typdefault: Option<String>,
});

catalog_row!(/// `pg_proc`. Reads up to `proconfig`; `prosqlbody` (often compressed)
/// is also kept apart, see `CatalogSnapshot::proc_sqlbody`.
/// `proargdefaults` is `nodeToString` text, read by the query crate.
PgProc = 1255; {
    oid: Oid, proname: String, pronamespace: Oid, proowner: Oid, prolang: Oid,
    procost: f32, prorows: f32, provariadic: Oid, prosupport: Oid, prokind: u8,
    prosecdef: bool, proleakproof: bool, proisstrict: bool, proretset: bool,
    provolatile: u8, proparallel: u8, pronargs: i16, pronargdefaults: i16,
    prorettype: Oid, proargtypes: Vec<Oid>, proallargtypes: Option<Vec<Oid>>,
    proargmodes: Option<Vec<u8>>, proargnames: Option<Vec<String>>,
    proargdefaults: Option<String>, protrftypes: Option<Vec<Oid>>, prosrc: String,
    probin: Option<String>, proconfig: Option<Vec<String>>,
});

catalog_row!(/// `pg_language`.
PgLanguage = 2612; {
    oid: Oid, lanname: String, lanowner: Oid, lanispl: bool, lanpltrusted: bool,
    lanplcallfoid: Oid, laninline: Oid, lanvalidator: Oid,
});

catalog_row!(/// `pg_operator`.
PgOperator = 2617; {
    oid: Oid, oprname: String, oprnamespace: Oid, oprowner: Oid, oprkind: u8,
    oprcanmerge: bool, oprcanhash: bool, oprleft: Oid, oprright: Oid, oprresult: Oid,
    oprcom: Oid, oprnegate: Oid, oprcode: Oid, oprrest: Oid, oprjoin: Oid,
});

catalog_row!(/// `pg_aggregate`. `agginitval` is the transition state's initial value
/// as text (the transition type's input function reads it), NULL for none.
PgAggregate = 2600; {
    aggfnoid: Oid, aggkind: u8, aggnumdirectargs: i16, aggtransfn: Oid, aggfinalfn: Oid,
    aggcombinefn: Oid, aggserialfn: Oid, aggdeserialfn: Oid, aggmtransfn: Oid,
    aggminvtransfn: Oid, aggmfinalfn: Oid, aggfinalextra: bool, aggmfinalextra: bool,
    aggfinalmodify: u8, aggmfinalmodify: u8, aggsortop: Oid, aggtranstype: Oid,
    aggtransspace: i32, aggmtranstype: Oid, aggmtransspace: i32, agginitval: Option<String>,
    aggminitval: Option<String>,
});

catalog_row!(/// `pg_cast`.
PgCast = 2605; {
    oid: Oid, castsource: Oid, casttarget: Oid, castfunc: Oid, castcontext: u8,
    castmethod: u8,
});

catalog_row!(/// `pg_transform`.
PgTransform = 3576; { oid: Oid, trftype: Oid, trflang: Oid, trffromsql: Oid, trftosql: Oid });

catalog_row!(/// `pg_attrdef`. `adbin` is the `nodeToString` text of the default
/// expression; parsing it (readfuncs.c) is the analyzer's job.
PgAttrdef = 2604; { oid: Oid, adrelid: Oid, adnum: i16, adbin: String });

catalog_row!(/// `pg_constraint`. `conbin` is `nodeToString` text.
PgConstraint = 2606; {
    oid: Oid, conname: String, connamespace: Oid, contype: u8, condeferrable: bool,
    condeferred: bool, conenforced: bool, convalidated: bool, conrelid: Oid,
    contypid: Oid, conindid: Oid, conparentid: Oid, confrelid: Oid, confupdtype: u8,
    confdeltype: u8, confmatchtype: u8, conislocal: bool,
    coninhcount: i16, connoinherit: bool, conkey: Option<Vec<i16>>,
    confkey: Option<Vec<i16>>, conpfeqop: Option<Vec<Oid>>, conppeqop: Option<Vec<Oid>>,
    conffeqop: Option<Vec<Oid>>, confdelsetcols: Option<Vec<i16>>, conbin: Option<String>,
    conperiod: bool, conexclop: Option<Vec<Oid>>,
});

catalog_row!(/// `pg_range`.
PgRange = 3541; {
    rngtypid: Oid, rngsubtype: Oid, rngmultitypid: Oid, rngcollation: Oid, rngsubopc: Oid,
    rngcanonical: Oid, rngsubdiff: Oid,
});

catalog_row!(/// `pg_enum`.
PgEnum = 3501; { oid: Oid, enumtypid: Oid, enumsortorder: f32, enumlabel: String });

catalog_row!(/// `pg_partitioned_table`.
PgPartitionedTable = 3350; {
    partrelid: Oid, partstrat: u8, partnatts: i16, partdefid: Oid, partattrs: Vec<i16>,
    partclass: Vec<Oid>, partcollation: Vec<Oid>, partexprs: Option<String>,
});

/// `pg_inherits`. `xmin`: the row version's (whether a pending detach is
/// visible to a snapshot, pg_inherits.c find_inheritance_children_extended);
/// 0 for rows this snapshot built itself.
#[derive(Clone, Debug, PartialEq)]
pub struct PgInherits {
    pub inhrelid: Oid,
    pub inhparent: Oid,
    pub inhseqno: i32,
    pub inhdetachpending: bool,
    pub xmin: u32,
}

impl Row for PgInherits {
    const RELID: Oid = 2611;
    const COLUMNS: &'static [&'static str] =
        &["inhrelid", "inhparent", "inhseqno", "inhdetachpending"];
    fn from_values(v: &[Option<Datum>]) -> Result<Self, &'static str> {
        let f = |i: usize| v.get(i).and_then(|d| d.as_ref());
        Ok(PgInherits {
            inhrelid: FromDatum::from_datum(f(0)).ok_or("inhrelid")?,
            inhparent: FromDatum::from_datum(f(1)).ok_or("inhparent")?,
            inhseqno: FromDatum::from_datum(f(2)).ok_or("inhseqno")?,
            inhdetachpending: FromDatum::from_datum(f(3)).ok_or("inhdetachpending")?,
            xmin: 0,
        })
    }
    fn set_xmin(&mut self, xmin: u32) {
        self.xmin = xmin;
    }
}

catalog_row!(/// `pg_collation`.
PgCollation = 3456; {
    oid: Oid, collname: String, collnamespace: Oid, collowner: Oid, collprovider: u8,
    collisdeterministic: bool, collencoding: i32, collcollate: Option<String>,
    collctype: Option<String>, colllocale: Option<String>, collicurules: Option<String>,
    collversion: Option<String>,
});

catalog_row!(/// `pg_conversion`.
PgConversion = 2607; {
    oid: Oid, conname: String, connamespace: Oid, conowner: Oid, conforencoding: i32,
    contoencoding: i32, conproc: Oid, condefault: bool,
});

catalog_row!(/// `pg_index`.
PgIndex = 2610; {
    indexrelid: Oid, indrelid: Oid, indnatts: i16, indnkeyatts: i16, indisunique: bool,
    indnullsnotdistinct: bool, indisprimary: bool, indisexclusion: bool, indimmediate: bool,
    indisclustered: bool, indisvalid: bool, indcheckxmin: bool, indisready: bool,
    indislive: bool, indisreplident: bool, indkey: Vec<i16>, indcollation: Vec<Oid>,
    indclass: Vec<Oid>, indoption: Vec<i16>, indexprs: Option<String>, indpred: Option<String>,
});

catalog_row!(/// `pg_am`.
PgAm = 2601; { oid: Oid, amname: String, amhandler: Oid, amtype: u8 });

catalog_row!(/// `pg_opclass`.
PgOpclass = 2616; {
    oid: Oid, opcmethod: Oid, opcname: String, opcnamespace: Oid, opcowner: Oid,
    opcfamily: Oid, opcintype: Oid, opcdefault: bool, opckeytype: Oid,
});

catalog_row!(/// `pg_opfamily`.
PgOpfamily = 2753; {
    oid: Oid, opfmethod: Oid, opfname: String, opfnamespace: Oid, opfowner: Oid,
});

catalog_row!(/// `pg_amop`.
PgAmop = 2602; {
    oid: Oid, amopfamily: Oid, amoplefttype: Oid, amoprighttype: Oid, amopstrategy: i16,
    amoppurpose: u8, amopopr: Oid, amopmethod: Oid, amopsortfamily: Oid,
});

catalog_row!(/// `pg_amproc`.
PgAmproc = 2603; {
    oid: Oid, amprocfamily: Oid, amproclefttype: Oid, amprocrighttype: Oid,
    amprocnum: i16, amproc: Oid,
});

#[cfg(test)]
mod tests {
    use super::*;

    /// An `int2[]` with a NULL, as `'{1,NULL,3}'::int2[]` is laid out.
    #[test]
    fn array_with_nulls() {
        let mut b = Vec::new();
        for w in [1i32, 32, 21] {
            b.extend(w.to_le_bytes()); // ndim, dataoffset, elemtype
        }
        b.extend(3i32.to_le_bytes()); // dims
        b.extend(1i32.to_le_bytes()); // lbound
        b.push(0b101); // null bitmap
        b.extend([0; 7]); // pad to dataoffset 32 (28 without the header)
        b.extend(1i16.to_le_bytes());
        b.extend(3i16.to_le_bytes());
        let e = array_elems(&b, 2, b's').unwrap();
        let v: Vec<_> = e.iter().map(|d| d.as_ref().map(|d| d.as_i16())).collect();
        assert_eq!(v, [Some(1), None, Some(3)]);
        assert_eq!(Vec::<i16>::from_datum(Some(&Datum::from_bytes(b))), None);
        assert_eq!(array_elems(&[1, 2], 2, b's'), None);
    }

    #[test]
    fn make_array_round_trips() {
        let a = make_array(21, 0, &[Datum::from_i16(1), Datum::from_i16(2)], 2, b's');
        assert_eq!(a.as_bytes().len(), 24); // int2vector "1 2": 24 + 2*2 - header
        assert_eq!(Vec::<i16>::from_datum(Some(&a)), Some(vec![1, 2]));
        let t = make_array(
            25,
            1,
            &[Datum::from_bytes(&b"pg_attver=24771256"[..])],
            -1,
            b'i',
        );
        assert_eq!(t.as_bytes().len(), 44); // 48-byte array: 24 + 4 + 18 + pad
        let e = array_elems(t.as_bytes(), -1, b'i').unwrap();
        assert_eq!(e, [Some(Datum::from_bytes(&b"pg_attver=24771256"[..]))]);
    }
}

/// `text` shared between snapshots (big node trees).
impl FromDatum for std::sync::Arc<str> {
    fn from_datum(d: Option<&Datum>) -> Option<Self> {
        let b = d?.as_arc()?;
        Some(String::from_utf8_lossy(b).into())
    }
}

catalog_row!(/// `pg_trigger`. `tgargs` is the raw bytea (each argument NUL-terminated);
/// `tgqual` is `nodeToString` text over OLD (varno 1) and NEW (varno 2).
PgTrigger = 2620; {
    oid: Oid, tgrelid: Oid, tgparentid: Oid, tgname: String, tgfoid: Oid, tgtype: i16,
    tgenabled: u8, tgisinternal: bool, tgconstrrelid: Oid, tgconstrindid: Oid,
    tgconstraint: Oid, tgdeferrable: bool, tginitdeferred: bool, tgnargs: i16,
    tgattr: Vec<i16>, tgargs: Datum, tgqual: Option<std::sync::Arc<str>>,
    tgoldtable: Option<String>, tgnewtable: Option<String>,
});

impl PgTrigger {
    /// The arguments (`tgargs` split at the NULs).
    pub fn args(&self) -> Vec<String> {
        let b = self.tgargs.as_bytes();
        let mut out: Vec<String> = b
            .split(|&c| c == 0)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        out.truncate(self.tgnargs.max(0) as usize);
        out
    }
}

catalog_row!(/// `pg_rewrite`. `ev_qual` and `ev_action` are `nodeToString` text.
PgRewrite = 2618; {
    oid: Oid, rulename: String, ev_class: Oid, ev_type: u8, ev_enabled: u8, is_instead: bool,
    ev_qual: std::sync::Arc<str>, ev_action: std::sync::Arc<str>,
});

catalog_row!(/// `pg_policy`. `polqual` and `polwithcheck` are `nodeToString` text;
/// `polroles` holds 0 for PUBLIC.
PgPolicy = 3256; {
    oid: Oid, polname: String, polrelid: Oid, polcmd: u8, polpermissive: bool,
    polroles: Vec<Oid>, polqual: Option<std::sync::Arc<str>>,
    polwithcheck: Option<std::sync::Arc<str>>,
});

catalog_row!(/// `pg_statistic_ext`. `stxexprs` is `nodeToString` text (a list of expressions
/// over varno 1); `stxkeys` an int2vector, `stxkind` a `"char"[]`.
PgStatisticExt = 3381; {
    oid: Oid, stxrelid: Oid, stxname: String, stxnamespace: Oid, stxowner: Oid,
    stxkeys: Vec<i16>, stxstattarget: Option<i16>, stxkind: Vec<u8>,
    stxexprs: Option<std::sync::Arc<str>>,
});

catalog_row!(/// `pg_event_trigger`.
PgEventTrigger = 3466; {
    oid: Oid, evtname: String, evtevent: String, evtowner: Oid, evtfoid: Oid,
    evtenabled: u8, evttags: Option<Vec<String>>,
});

catalog_row!(/// `pg_default_acl`; `defaclobjtype` is r, S, f, T, n or L.
PgDefaultAcl = 826; { oid: Oid, defaclrole: Oid, defaclnamespace: Oid, defaclobjtype: u8 });

catalog_row!(/// `pg_publication`.
PgPublication = 6104; {
    oid: Oid, pubname: String, pubowner: Oid, puballtables: bool, puballsequences: bool,
    pubinsert: bool, pubupdate: bool, pubdelete: bool, pubtruncate: bool, pubviaroot: bool,
    pubgencols: u8,
});

catalog_row!(/// `pg_publication_rel`; `prqual` is `nodeToString` text, `prattrs` an int2vector.
PgPublicationRel = 6106; {
    oid: Oid, prpubid: Oid, prrelid: Oid, prexcept: bool,
    prqual: Option<std::sync::Arc<str>>, prattrs: Option<Vec<i16>>,
});

catalog_row!(/// `pg_publication_namespace`.
PgPublicationNamespace = 6237; { oid: Oid, pnpubid: Oid, pnnspid: Oid });

catalog_row!(/// `pg_subscription` (shared; `subskiplsn` is a pg_lsn).
PgSubscription = 6100; {
    oid: Oid, subdbid: Oid, subskiplsn: i64, subname: String, subowner: Oid,
    subenabled: bool, subbinary: bool, substream: u8, subtwophasestate: u8,
    subdisableonerr: bool, subpasswordrequired: bool, subrunasowner: bool, subfailover: bool,
    subretaindeadtuples: bool, submaxretention: i32, subretentionactive: bool, subserver: Oid,
    subconninfo: Option<String>, subslotname: Option<String>, subsynccommit: String,
    subwalrcvtimeout: String, subpublications: Vec<String>, suborigin: Option<String>,
});

catalog_row!(/// `pg_subscription_rel`.
PgSubscriptionRel = 6102; {
    srsubid: Oid, srrelid: Oid, srsubstate: u8, srsublsn: Option<i64>,
});

catalog_row!(/// `pg_foreign_data_wrapper` (`fdwacl` is in `Rows::acls`).
PgForeignDataWrapper = 2328; {
    oid: Oid, fdwname: String, fdwowner: Oid, fdwhandler: Oid, fdwvalidator: Oid,
    fdwconnection: Oid, fdwoptions: Option<Vec<String>>,
});

catalog_row!(/// `pg_foreign_server` (`srvacl` is in `Rows::acls`).
PgForeignServer = 1417; {
    oid: Oid, srvname: String, srvowner: Oid, srvfdw: Oid, srvtype: Option<String>,
    srvversion: Option<String>, srvoptions: Option<Vec<String>>,
});

catalog_row!(/// `pg_user_mapping`; `umuser` 0 is PUBLIC.
PgUserMapping = 1418; {
    oid: Oid, umuser: Oid, umserver: Oid, umoptions: Option<Vec<String>>,
});

catalog_row!(/// `pg_foreign_table`.
PgForeignTable = 3118; { ftrelid: Oid, ftserver: Oid, ftoptions: Option<Vec<String>> });

catalog_row!(/// `pg_ts_parser`.
PgTsParser = 3601; { oid: Oid, prsname: String, prsnamespace: Oid });

catalog_row!(/// `pg_ts_template`; `tmplinit` and `tmpllexize` are `regproc` (0: none).
PgTsTemplate = 3764; {
    oid: Oid, tmplname: String, tmplnamespace: Oid, tmplinit: Oid, tmpllexize: Oid,
});

catalog_row!(/// `pg_ts_dict`.
PgTsDict = 3600; {
    oid: Oid, dictname: String, dictnamespace: Oid, dictowner: Oid, dicttemplate: Oid,
    dictinitoption: Option<String>,
});

catalog_row!(/// `pg_ts_config`.
PgTsConfig = 3602; {
    oid: Oid, cfgname: String, cfgnamespace: Oid, cfgowner: Oid, cfgparser: Oid,
});

catalog_row!(/// `pg_extension` (without `extconfig` and `extcondition`).
PgExtension = 3079; {
    oid: Oid, extname: String, extowner: Oid, extnamespace: Oid, extrelocatable: bool,
    extversion: String,
});

catalog_row!(/// `pg_ts_config_map`.
PgTsConfigMap = 3603; { mapcfg: Oid, maptokentype: i32, mapseqno: i32, mapdict: Oid });
