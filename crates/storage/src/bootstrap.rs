//! Hardcoded tuple descriptors for the catalogs needed before `pg_attribute`
//! can be read (upstream gets these from `schemapg.h`, generated from
//! src/include/catalog/pg_*.h). Everything else should be described from
//! `pg_attribute` rows. A test checks these against a stock `pg_attribute`.

use crate::{Attr, Oid};

pub const PG_TYPE: Oid = 1247;
pub const PG_ATTRIBUTE: Oid = 1249;
pub const PG_PROC: Oid = 1255;
pub const PG_CLASS: Oid = 1259;
pub const PG_DATABASE: Oid = 1262;
pub const PG_NAMESPACE: Oid = 2615;

/// (attlen, attbyval, attalign, attstorage) of the column types used below,
/// from src/include/catalog/pg_type.dat.
fn type_info(typid: Oid) -> (i16, bool, u8, u8) {
    match typid {
        16 | 18 => (1, true, b'c', b'p'),                 // bool, char
        19 => (64, false, b'c', b'p'),                    // name
        21 => (2, true, b's', b'p'),                      // int2
        23 | 24 | 26 | 28 | 700 => (4, true, b'i', b'p'), // int4 regproc oid xid float4
        25 | 194 | 1009 => (-1, false, b'i', b'x'),       // text pg_node_tree _text
        1034 | 2277 => (-1, false, b'd', b'x'),           // _aclitem anyarray
        _ => unreachable!("type {typid} missing from bootstrap::type_info"),
    }
}

const BOOL: Oid = 16;
const CHAR: Oid = 18;
const NAME: Oid = 19;
const INT2: Oid = 21;
const INT4: Oid = 23;
const REGPROC: Oid = 24;
const TEXT: Oid = 25;
const OID: Oid = 26;
const XID: Oid = 28;
const PG_NODE_TREE: Oid = 194;
const FLOAT4: Oid = 700;
const TEXT_ARRAY: Oid = 1009;
const ACLITEM_ARRAY: Oid = 1034;
const ANYARRAY: Oid = 2277;

#[rustfmt::skip]
const CLASS: &[(&str, Oid)] = &[
    ("oid", OID), ("relname", NAME), ("relnamespace", OID), ("reltype", OID),
    ("reloftype", OID), ("relowner", OID), ("relam", OID), ("relfilenode", OID),
    ("reltablespace", OID), ("relpages", INT4), ("reltuples", FLOAT4),
    ("relallvisible", INT4), ("relallfrozen", INT4), ("reltoastrelid", OID),
    ("relhasindex", BOOL), ("relisshared", BOOL), ("relpersistence", CHAR),
    ("relkind", CHAR), ("relnatts", INT2), ("relchecks", INT2),
    ("relhasrules", BOOL), ("relhastriggers", BOOL), ("relhassubclass", BOOL),
    ("relrowsecurity", BOOL), ("relforcerowsecurity", BOOL),
    ("relispopulated", BOOL), ("relreplident", CHAR), ("relispartition", BOOL),
    ("relrewrite", OID), ("relfrozenxid", XID), ("relminmxid", XID),
    ("relacl", ACLITEM_ARRAY), ("reloptions", TEXT_ARRAY),
    ("relpartbound", PG_NODE_TREE),
];

#[rustfmt::skip]
const ATTRIBUTE: &[(&str, Oid)] = &[
    ("attrelid", OID), ("attname", NAME), ("atttypid", OID), ("attlen", INT2),
    ("attnum", INT2), ("atttypmod", INT4), ("attndims", INT2),
    ("attbyval", BOOL), ("attalign", CHAR), ("attstorage", CHAR),
    ("attcompression", CHAR), ("attnotnull", BOOL), ("atthasdef", BOOL),
    ("atthasmissing", BOOL), ("attidentity", CHAR), ("attgenerated", CHAR),
    ("attisdropped", BOOL), ("attislocal", BOOL), ("attinhcount", INT2),
    ("attcollation", OID), ("attstattarget", INT2), ("attacl", ACLITEM_ARRAY),
    ("attoptions", TEXT_ARRAY), ("attfdwoptions", TEXT_ARRAY),
    ("attmissingval", ANYARRAY),
];

#[rustfmt::skip]
const TYPE: &[(&str, Oid)] = &[
    ("oid", OID), ("typname", NAME), ("typnamespace", OID), ("typowner", OID),
    ("typlen", INT2), ("typbyval", BOOL), ("typtype", CHAR),
    ("typcategory", CHAR), ("typispreferred", BOOL), ("typisdefined", BOOL),
    ("typdelim", CHAR), ("typrelid", OID), ("typsubscript", REGPROC),
    ("typelem", OID), ("typarray", OID), ("typinput", REGPROC),
    ("typoutput", REGPROC), ("typreceive", REGPROC), ("typsend", REGPROC),
    ("typmodin", REGPROC), ("typmodout", REGPROC), ("typanalyze", REGPROC),
    ("typalign", CHAR), ("typstorage", CHAR), ("typnotnull", BOOL),
    ("typbasetype", OID), ("typtypmod", INT4), ("typndims", INT4),
    ("typcollation", OID), ("typdefaultbin", PG_NODE_TREE),
    ("typdefault", TEXT), ("typacl", ACLITEM_ARRAY),
];

#[rustfmt::skip]
const NAMESPACE: &[(&str, Oid)] = &[
    ("oid", OID), ("nspname", NAME), ("nspowner", OID), ("nspacl", ACLITEM_ARRAY),
];

#[rustfmt::skip]
const DATABASE: &[(&str, Oid)] = &[
    ("oid", OID), ("datname", NAME), ("datdba", OID), ("encoding", INT4),
    ("datlocprovider", CHAR), ("datistemplate", BOOL), ("datallowconn", BOOL),
    ("dathasloginevt", BOOL), ("datconnlimit", INT4), ("datfrozenxid", XID),
    ("datminmxid", XID), ("dattablespace", OID), ("datcollate", TEXT),
    ("datctype", TEXT), ("datlocale", TEXT), ("daticurules", TEXT),
    ("datcollversion", TEXT), ("datacl", ACLITEM_ARRAY),
];

/// The descriptor of a bootstrap catalog, by `pg_class.oid`.
pub fn desc(relid: Oid) -> Option<Vec<Attr>> {
    let cols = match relid {
        PG_CLASS => CLASS,
        PG_ATTRIBUTE => ATTRIBUTE,
        PG_TYPE => TYPE,
        PG_NAMESPACE => NAMESPACE,
        PG_DATABASE => DATABASE,
        _ => return None,
    };
    Some(
        cols.iter()
            .map(|&(name, typid)| {
                let (len, byval, align, storage) = type_info(typid);
                Attr {
                    name: name.into(),
                    typid,
                    len,
                    byval,
                    align,
                    storage,
                }
            })
            .collect(),
    )
}
