//! System catalogs, loaded from a data folder into an immutable snapshot
//! with the lookups upstream's syscaches (src/include/utils/syscache.h) and
//! namespace.c give.
//!
//! ```no_run
//! use std::sync::Arc;
//! let cluster = storage::Cluster::open("/path/to/data")?;
//! let cat = Arc::new(catalog::CatalogSnapshot::load(&cluster, "postgres")?);
//! let role = cat.authid_by_name("postgres").unwrap().oid;
//! let path = cat.search_path("\"$user\", public", role, None)?;
//! let relid = cat.range_var_get_relid(&path, None, None, "pg_class", false)?;
//! let cols = cat.columns(relid.unwrap()); // pg_attribute rows, attnum > 0
//! # Ok::<(), errors::PgError>(())
//! ```
//!
//! # Snapshots
//!
//! [`CatalogSnapshot`] is plain data: the rows ([`Rows`]) plus indexes over
//! them. There is no global state and nothing is invalidated in place. After
//! DDL, build a new snapshot, either by reloading from disk or with
//! `CatalogSnapshot::new(db, rows)` from edited rows, and swap the `Arc`.
//! Each catalog's rows ([`Cat`]) and the indexes over them are shared with
//! the snapshot they came from until edited, so that costs only the
//! catalogs a statement changed.
//! A [`SearchPath`] holds OIDs, so recompute it against the new snapshot.
//!
//! # Not here yet
//!
//! No ACL checks (every lookup acts as superuser). Temp namespaces are made
//! by `init_temp_namespace`, but which one is the session's is the caller's to
//! remember (it passes it to `search_path`). No TOAST (a TOASTed column we
//! read is an error, so we read only short columns).

mod acl;
mod aclcheck;
mod altertable;
mod castagg;
mod cat;
mod collation;
mod constraint;
mod conversion;
mod database;
mod ddl;
mod defacl;
mod evtrig;
mod extension;
mod foreign;
mod index;
mod indexing;
mod init_privs;
mod largeobject;
mod misccmds;
mod namespace;
mod objlock;
mod opcmds;
mod origin;
pub use origin::PG_REPLICATION_ORIGIN;
mod parameter_acl;
mod partition;
mod policy;
mod proc_ddl;
mod publication;
mod rawtuple;
pub mod record;
mod roles;
mod rows;
mod schema;
mod sequence;
mod statext;
mod statistic;
mod tablecmds;
mod tablespace;
pub use tablespace::SpcCosts;
mod trigger;
mod tsearch;
mod typecmds;
pub mod typecmp;
mod view;

pub use acl::*;
pub use aclcheck::*;
pub use altertable::ConstraintChange;
pub use castagg::{AggDef, PG_TRANSFORM};
pub use cat::{Attrs, Cat, Split, SplitRow};
pub use collation::{NewCollation, PG_COLLATION};
pub use constraint::{FkSide, IndexConstraint, NewCheck, NewForeignKey};
pub use conversion::PG_CONVERSION;
pub use database::{CreateDatabase, encoding_by_name, encoding_name, valid_server_encoding};
pub use ddl::{ColumnDef, CreateTable, build_empty_btree, make_object_name};
pub use defacl::{PG_DEFAULT_ACL, aclitemsort};
pub use evtrig::PG_EVENT_TRIGGER;
pub use extension::PG_EXTENSION;
pub use foreign::{
    FdwAlter, PG_FOREIGN_DATA_WRAPPER, PG_FOREIGN_SERVER, PG_FOREIGN_TABLE, PG_USER_MAPPING,
};
pub use index::{CreateIndex, INDOPTION_DESC, INDOPTION_NULLS_FIRST, IndexColumn};
pub use largeobject::{
    LOBLKSIZE, LoMeta, MAX_LARGE_OBJECT_SIZE, PG_LARGEOBJECT, PG_LARGEOBJECT_METADATA,
};
pub use misccmds::PG_LANGUAGE;
pub use namespace::{FuncCandidate, FuncOpts, SearchPath, fgc};
pub use opcmds::{
    FamilyMember, OpclassDef, PG_AM, PG_AMOP, PG_AMPROC, PG_OPCLASS, PG_OPERATOR, PG_OPFAMILY,
};
pub use parameter_acl::PG_PARAMETER_ACL;
pub use partition::PartitionKeyDef;
pub use policy::{NewPolicy, PG_POLICY};
pub use proc_ddl::{C_LANGUAGE_ID, ProcDef, SQL_LANGUAGE_ID};
pub use publication::{
    NewSubscription, PG_PUBLICATION, PG_PUBLICATION_NAMESPACE, PG_PUBLICATION_REL, PG_SUBSCRIPTION,
    PG_SUBSCRIPTION_REL, PubFlags, SubEd,
};
pub use rawtuple::Tuple;
pub use roles::{NewRole, ShDep};
pub use rows::*;
pub use schema::object_is_pinned;
pub use sequence::{NewSequence, PG_SEQUENCE, SeqForm};
pub const PG_STATISTIC_RELID: Oid = 2619;
pub use statext::{NewStatExt, PG_STATISTIC_EXT, PG_STATISTIC_EXT_DATA};
pub use statistic::{StatExtData, Statistics};
pub use tablecmds::{ColumnType, NewStorage};
pub use trigger::{NewTrigger, PG_TRIGGER};
pub use tsearch::{PG_TS_CONFIG, PG_TS_CONFIG_MAP, PG_TS_DICT, PG_TS_PARSER, PG_TS_TEMPLATE};
pub use typecmds::basetype::{BaseTypeDef, TypeParams};
pub use typecmds::domain::DomainDef;
pub use typecmds::{DropPlan, ObjAddr, RangeDef};
pub use view::NewRule;

use errors::{Result, error, sqlstate};
use std::collections::HashMap;
use std::hash::Hash;
use storage::{Attr, Cluster, Db, Oid, RelFileLocator, bootstrap};
use types::{Builtin, Datum, Support, TypeIo};

/// `pg_language.oid` of `internal`.
pub const INTERNAL_LANGUAGE_ID: Oid = 12;
/// `pg_namespace.oid` of `pg_catalog`.
pub const PG_CATALOG_NAMESPACE: Oid = 11;

/// All the catalog rows a snapshot is built from.
#[derive(Clone, Debug, Default)]
pub struct Rows {
    pub database: Cat<PgDatabase>,
    pub authid: Cat<PgAuthid>,
    pub auth_members: Cat<PgAuthMembers>,
    /// The non-NULL ACL columns, by `(classid, objid, objsubid)`.
    pub acls: Acls,
    pub namespace: Cat<PgNamespace>,
    pub class: Split<PgClass>,
    pub attribute: Attrs,
    pub typ: Split<PgType>,
    pub proc: Cat<PgProc>,
    pub aggregate: Cat<PgAggregate>,
    pub operator: Cat<PgOperator>,
    pub cast: Cat<PgCast>,
    pub transform: Cat<PgTransform>,
    pub attrdef: Cat<PgAttrdef>,
    pub constraint: Split<PgConstraint>,
    pub collation: Cat<PgCollation>,
    pub conversion: Cat<PgConversion>,
    pub am: Cat<PgAm>,
    pub opclass: Cat<PgOpclass>,
    pub opfamily: Cat<PgOpfamily>,
    pub amop: Cat<PgAmop>,
    pub amproc: Cat<PgAmproc>,
    pub db_role_setting: Cat<PgDbRoleSetting>,
    pub parameter_acl: Cat<PgParameterAcl>,
    pub language: Cat<PgLanguage>,
    pub inherits: Cat<PgInherits>,
    pub partitioned_table: Cat<PgPartitionedTable>,
    pub range: Cat<PgRange>,
    pub enums: Cat<PgEnum>,
    pub ts_parser: Cat<PgTsParser>,
    pub ts_template: Cat<PgTsTemplate>,
    pub ts_dict: Cat<PgTsDict>,
    pub ts_config: Cat<PgTsConfig>,
    pub ts_config_map: Cat<PgTsConfigMap>,
    pub extension: Cat<PgExtension>,
    pub rewrite: Cat<PgRewrite>,
    pub policy: Cat<PgPolicy>,
    pub statistic_ext: Cat<PgStatisticExt>,
    /// pg_statistic, by column.
    pub statistic: Statistics,
    /// pg_statistic_ext_data, by object.
    pub statext_data: statistic::StatExtData,
    pub event_trigger: Cat<PgEventTrigger>,
    pub default_acl: Cat<PgDefaultAcl>,
    pub publication: Cat<PgPublication>,
    pub publication_rel: Cat<PgPublicationRel>,
    pub publication_namespace: Cat<PgPublicationNamespace>,
    /// This database's subscriptions (pg_subscription is shared).
    pub subscription: Cat<PgSubscription>,
    pub subscription_rel: Cat<PgSubscriptionRel>,
    pub fdw: Cat<PgForeignDataWrapper>,
    pub foreign_server: Cat<PgForeignServer>,
    pub user_mapping: Cat<PgUserMapping>,
    pub foreign_table: Cat<PgForeignTable>,
    pub trigger: Cat<PgTrigger>,
    pub index: Split<PgIndex>,
    /// `pg_proc.prosqlbody` by function, for those that have one; `None`
    /// if it is stored compressed or out of line (no TOAST reads yet).
    pub sqlbody: std::sync::Arc<HashMap<Oid, Option<String>>>,
    /// Identity columns' sequences (`getIdentitySequence`): the
    /// `pg_depend` internal dependencies of sequences on columns, as
    /// `(sequence, table, attnum)`.
    pub identity_seqs: Vec<(Oid, Oid, i16)>,
    /// The transaction whose relation map changes this snapshot sees
    /// (`Cluster::pending_relmap`; 0: none). Once it ends they are in
    /// `pg_filenode.map` or gone, so a published snapshot needs no reset.
    pub relmap_xid: storage::TransactionId,
    /// The blessed anonymous row types (`Cluster::record_types`).
    pub record_types: std::sync::Arc<storage::heap::RecordTypes>,
    /// The extension libraries linked into the server, shared by all
    /// snapshots (the server's list; none in [`CatalogSnapshot::load`]).
    pub libraries: std::sync::Arc<ext::Libraries>,
    /// Indexes of a relation just rewritten (VACUUM FULL, CLUSTER) that
    /// aren't rebuilt yet: catalog writes skip them (index.c
    /// `SetReindexPending`, `ReindexIsProcessingIndex`).
    pub pending_reindex: Vec<Oid>,
    /// Keeps the files `class` names after a rewrite removes them, while
    /// these rows live ([`storage::CatalogPin`]).
    pub class_pin: storage::CatalogPin,
    /// [`CatalogSnapshot::btree`]'s descriptors of catalog indexes, shared
    /// by the snapshots these rows are carried into (stock's relcache
    /// keeps them across commands); checked against the index's locator.
    pub catalog_btrees: CatalogBtrees,
}

/// [`Rows::acls`]: shared between snapshots until changed, like [`Cat`].
#[derive(Clone, Debug, Default)]
pub struct Acls(std::sync::Arc<AclMap>);

/// The non-NULL ACL columns, by `(classid, objid, objsubid)`.
pub type AclMap = HashMap<(Oid, Oid, i16), Vec<AclItem>, FastHash>;

impl std::ops::Deref for Acls {
    type Target = AclMap;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Acls {
    fn deref_mut(&mut self) -> &mut Self::Target {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

impl From<AclMap> for Acls {
    fn from(m: AclMap) -> Self {
        Acls(m.into())
    }
}

impl PartialEq for Acls {
    fn eq(&self, o: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &o.0) || self.0 == o.0
    }
}

impl Acls {
    /// `HashMap::retain`, copying the map only if something goes.
    pub fn retain(&mut self, mut keep: impl FnMut(&(Oid, Oid, i16), &Vec<AclItem>) -> bool) {
        if self.0.iter().any(|(k, v)| !keep(k, v)) {
            std::sync::Arc::make_mut(&mut self.0).retain(|k, v| keep(k, v));
        }
    }
}

type Ix<K> = std::sync::Arc<HashMap<K, usize, FastHash>>;
type Multi<K> = std::sync::Arc<HashMap<K, Vec<usize>, FastHash>>;
/// An index over each part of a [`Split`]: `sys`'s, `user`'s. A
/// `(name, namespace)` index is keyed by [`name_key`], so building it
/// copies no names; lookups compare the row (a hash collision falls back
/// to a scan).
type Ix2<K> = (Ix<K>, Ix<K>);

/// `build` over each part of `rows`, cached with the part.
fn split_ix<R: Clone, T: Clone + Send + Sync + 'static>(
    rows: &Split<R>,
    build: impl Fn(&[R]) -> T,
) -> (T, T) {
    (rows.sys.indexed(&build), rows.user.indexed(&build))
}

/// [`get`] by OID in the part the OID is in.
fn get_split<'a, R>(rows: &'a Split<R>, ix: &Ix2<Oid>, oid: Oid) -> Option<&'a R> {
    match Split::<R>::is_sys(oid) {
        true => get(&rows.sys, &ix.0, &oid),
        false => get(&rows.user, &ix.1, &oid),
    }
}

/// [`list`] over both parts.
fn list_split<'a, R>(
    rows: &'a Split<R>,
    ix: &'a (Multi<Oid>, Multi<Oid>),
    key: Oid,
) -> impl Iterator<Item = &'a R> + use<'a, R> {
    list(&rows.sys, &ix.0, &key).chain(list(&rows.user, &ix.1, &key))
}

/// A (name, namespace) lookup in an [`Ix2`] by [`name_key`]: the row `is` accepts
/// (the last one, as a scan from the end would find).
fn by_name_split<'a, R>(
    rows: &'a Split<R>,
    ix: &Ix2<u64>,
    key: u64,
    is: impl Fn(&&'a R) -> bool,
) -> Option<&'a R> {
    // Every row's key is indexed: a key in neither part means no such row
    // (a miss, e.g. pg_catalog first on the search path, scanned all rows).
    let mut seen = false;
    [(&rows.user, &ix.1), (&rows.sys, &ix.0)]
        .into_iter()
        .find_map(|(r, ix)| {
            let row = &r[*ix.get(&key)?];
            seen = true;
            Some(row).filter(&is)
        })
        .or_else(|| seen.then(|| rows.iter().rfind(&is)).flatten())
}

fn name_key(name: &str, nsp: Oid) -> u64 {
    use std::hash::BuildHasher;
    FastHash::default().hash_one((name, nsp))
}

/// The syscache indexes' hasher: keys are OIDs and names, hashed on every
/// catalog lookup; SipHash cost several percent of a one-row query.
pub type FastHash = std::hash::BuildHasherDefault<FxHasher>;

/// rustc's FxHash: multiply-rotate per word.
#[derive(Default)]
pub struct FxHasher(u64);

impl std::hash::Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            self.write_u64(u64::from_le_bytes(*c));
        }
        for &b in rest {
            self.write_u64(b as u64);
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64);
    }
    fn write_u16(&mut self, i: u16) {
        self.write_u64(i as u64);
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

/// The catalogs of one database (plus the shared ones), indexed.
/// Every index maps a syscache key to positions in [`Rows`].
pub struct CatalogSnapshot {
    /// The database this snapshot is for.
    pub db: Db,
    /// [`CatalogSnapshot::tablespace_page_costs`], scanned once per
    /// snapshot (spccache.c); a commit that changed pg_tablespace
    /// rereads the shared catalogs into a new snapshot.
    pub(crate) spc_costs: std::sync::OnceLock<Vec<SpcCosts>>,
    /// [`CatalogSnapshot::has_unpopulated_matview`], scanned once.
    unpopulated: std::sync::OnceLock<bool>,
    /// Some transaction wrote pg_tablespace through this snapshot: its
    /// uncommitted rows are not in the cache, so scan every time.
    pub(crate) spc_dirty: std::sync::atomic::AtomicBool,
    /// [`CatalogSnapshot::btree_cached`]'s descriptors, built once per
    /// snapshot and thread (the relcache entry's `rd_support`,
    /// `rd_indoption`, ...).
    btrees: PerThread<Oid, std::sync::Arc<storage::nbtree::BtIndex>>,
    /// [`CatalogSnapshot::rel_derived`]'s values, by relation and type
    /// (per thread, like `btrees`).
    derived: PerThread<(Oid, std::any::TypeId), Derived>,
    pub rows: Rows,
    database_oid: Ix<Oid>,
    database_name: Ix<String>,
    auth_oid: Ix<Oid>,
    auth_name: Ix<String>,
    nsp_oid: Ix<Oid>,
    nsp_name: Ix<String>,
    rel_oid: Ix2<Oid>,
    rel_name_nsp: Ix2<u64>,
    /// `attrelid` → attributes sorted by `attnum` (system columns first).
    /// By `attrelid`: [`cat::Attrs::sys`]'s, [`cat::Attrs::user`]'s.
    att_rel: (Multi<Oid>, Multi<Oid>),
    /// Some column is a VIRTUAL generated one (every query's rewrite asks).
    pub has_virtual: bool,
    type_oid: Ix2<Oid>,
    type_name_nsp: Ix2<u64>,
    proc_oid: Ix<Oid>,
    /// `proname` → procs in PROCNAMEARGSNSP order (args, then namespace).
    proc_name: Multi<String>,
    agg_fn: Ix<Oid>,
    oper_oid: Ix<Oid>,
    /// `oprname` → operators in OPERNAMENSP order (left, right, namespace).
    oper_name: Multi<String>,
    oper_key: Ix<(String, Oid, Oid, Oid)>,
    cast_key: Ix<(Oid, Oid)>,
    attrdef_key: Ix<(Oid, i16)>,
    con_oid: Ix2<Oid>,
    con_rel: (Multi<Oid>, Multi<Oid>),
    inh_parent: Multi<Oid>,
    inh_rel: Multi<Oid>,
    part_rel: Ix<Oid>,
    rng_type: Ix<Oid>,
    rng_multi: Ix<Oid>,
    enum_oid: Ix<Oid>,
    /// `enumtypid` → pg_enum positions in `enumsortorder` order.
    enum_type: Multi<Oid>,
    rule_rel: Multi<Oid>,
    pol_rel: Multi<Oid>,
    trig_oid: Ix<Oid>,
    trig_rel: Multi<Oid>,
    ind_oid: Ix2<Oid>,
    /// `indrelid` → the table's indexes, by OID (`RelationGetIndexList`).
    ind_rel: (Multi<Oid>, Multi<Oid>),
    coll_oid: Ix<Oid>,
    coll_key: Ix<(String, i32, Oid)>,
    am_oid: Ix<Oid>,
    am_name: Ix<String>,
    opc_oid: Ix<Oid>,
    opc_key: Ix<(Oid, String, Oid)>,
    opf_oid: Ix<Oid>,
    opf_key: Ix<(Oid, String, Oid)>,
    amop_strategy: Ix<(Oid, Oid, Oid, i16)>,
    amop_opr: Multi<Oid>,
    amproc_num: Ix<(Oid, Oid, Oid, i16)>,
    builtins: std::sync::Arc<HashMap<Oid, Builtin, FastHash>>,
    /// Strict functions on the extension API (not plain [`Builtin`]s).
    ext_strict: std::sync::Arc<HashMap<Oid, Support, FastHash>>,
    /// Index access method handlers on the extension API, by function OID.
    ext_am: std::sync::Arc<HashMap<Oid, &'static dyn ext::indexam::IndexAm, FastHash>>,
    type_io: std::sync::Arc<HashMap<Oid, TypeIo, FastHash>>,
    io_procs: std::sync::Arc<HashMap<Oid, Oid, FastHash>>,
    /// Text search dictionaries and configurations, built on first use.
    ts: std::sync::OnceLock<types::tsearch::config::TsCache>,
    /// What comparing records needs without the catalog, built on first use.
    record_dir: std::sync::OnceLock<std::sync::Arc<typecmp::RecordDir>>,
    /// Partitions pending detach are left out of the inheritance lookups
    /// (a snapshot that sees the detach: [`CatalogSnapshot::for_snapshot`]).
    omit_detached: bool,
    /// This snapshot with `omit_detached`, built on first use
    /// (relcache's `rd_partdesc_nodetached`).
    nodetached: std::sync::OnceLock<std::sync::Arc<CatalogSnapshot>>,
}

fn ix<R, K: Hash + Eq>(rows: &[R], key: impl Fn(&R) -> K) -> Ix<K> {
    std::sync::Arc::new(rows.iter().enumerate().map(|(i, r)| (key(r), i)).collect())
}

fn multi<R, K: Hash + Eq>(rows: &[R], key: impl Fn(&R) -> K) -> Multi<K> {
    let mut m: HashMap<K, Vec<usize>, FastHash> = HashMap::default();
    for (i, r) in rows.iter().enumerate() {
        m.entry(key(r)).or_default().push(i);
    }
    std::sync::Arc::new(m)
}

type Derived = std::sync::Arc<dyn std::any::Any + Send + Sync>;

/// A per-snapshot cache split by thread (session): each thread reads and
/// fills its own shard, with its own lock word and its own copies of the
/// values (their `Arc` counts included), so concurrent sessions running
/// the same statements write no common cache line (a relcache is per
/// backend too). Threads whose ids hash alike share a shard.
pub(crate) struct PerThread<K, V>(std::sync::OnceLock<Box<[Shard<K, V>]>>);

thread_local! {
    /// This thread's [`PerThread`] shard number, worked out once (not a
    /// `thread::current()` handle per lookup): the top bits of an FxHash of
    /// the sequential thread id spread like Fibonacci hashing.
    static THREAD_SHARD: usize = {
        use std::hash::BuildHasher;
        (FastHash::default().hash_one(std::thread::current().id()) >> 59) as usize
    };
}

#[repr(align(128))]
struct Shard<K, V>(std::sync::Mutex<HashMap<K, V, FastHash>>);

impl<K: Hash + Eq, V: Clone> PerThread<K, V> {
    const SHARDS: usize = 32;

    fn shard(&self) -> &std::sync::Mutex<HashMap<K, V, FastHash>> {
        let shards = self.0.get_or_init(|| {
            (0..Self::SHARDS)
                .map(|_| Shard(Default::default()))
                .collect()
        });
        &shards[THREAD_SHARD.with(|s| *s) % Self::SHARDS].0
    }

    pub(crate) fn get(&self, k: &K) -> Option<V> {
        self.shard().lock().unwrap().get(k).cloned()
    }

    pub(crate) fn insert(&self, k: K, v: V) {
        self.shard().lock().unwrap().insert(k, v);
    }
}

/// See [`Rows::catalog_btrees`].
#[derive(Clone, Default)]
pub struct CatalogBtrees(
    pub(crate) std::sync::Arc<PerThread<Oid, std::sync::Arc<storage::nbtree::BtIndex>>>,
);

impl std::fmt::Debug for CatalogBtrees {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CatalogBtrees")
    }
}

impl<K, V> Default for PerThread<K, V> {
    fn default() -> Self {
        PerThread(Default::default())
    }
}

/// The last value built for a key, kept with a catalog's indexes ([`Cat`]).
struct Memo<K, V>(std::sync::Mutex<Option<(K, V)>>);

impl<K, V> Default for Memo<K, V> {
    fn default() -> Self {
        Memo(std::sync::Mutex::new(None))
    }
}

impl<K, V: Clone> Memo<K, V> {
    /// The value kept if its key is `same`, else `build()` kept for `key`.
    fn get(&self, same: impl Fn(&K) -> bool, key: K, build: impl FnOnce() -> V) -> V {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, v)) = &*m
            && same(k)
        {
            return v.clone();
        }
        let v = build();
        *m = Some((key, v.clone()));
        v
    }
}

type Natives = (
    std::sync::Arc<HashMap<Oid, Builtin, FastHash>>,
    std::sync::Arc<HashMap<Oid, Support, FastHash>>,
    std::sync::Arc<HashMap<Oid, &'static dyn ext::indexam::IndexAm, FastHash>>,
);

/// The functions of `procs` the server runs natively: built-ins, and the
/// extension API's strict functions and index access method handlers.
fn natives_of(
    procs: &[PgProc],
    ext_db: ext::Database,
    sql_ascii: bool,
    libraries: &ext::Libraries,
) -> Natives {
    let mut builtins: HashMap<Oid, Builtin, FastHash> = HashMap::default();
    let mut ext_strict: HashMap<Oid, Support, FastHash> = HashMap::default();
    let mut ext_am: HashMap<Oid, &'static dyn ext::indexam::IndexAm, FastHash> = HashMap::default();
    for p in procs {
        let f = if p.prolang == INTERNAL_LANGUAGE_ID {
            (types::builtin_sql_ascii(&p.prosrc).filter(|_| sql_ascii))
                .or_else(|| types::builtin(&p.prosrc))
        } else if p.prolang == C_LANGUAGE_ID
            && let Some(probin) = p.probin.as_deref()
        {
            // an extension's C symbol (the extension API)
            match libraries.lookup(ext_db, probin, &p.prosrc) {
                Some(ext::Function::Strict(f)) => {
                    ext_strict.insert(p.oid, ext_strict_support(f));
                    None
                }
                Some(ext::Function::IndexAm(a)) => {
                    ext_am.insert(p.oid, a);
                    None
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(f) = f {
            builtins.insert(p.oid, f);
        }
    }
    (builtins.into(), ext_strict.into(), ext_am.into())
}

type TypeIos = (
    std::sync::Arc<HashMap<Oid, TypeIo, FastHash>>,
    std::sync::Arc<HashMap<Oid, Oid, FastHash>>,
);

/// The part of [`type_ios_of`] that depends on the built-in types only.
struct BuiltinIos {
    by_funcs: HashMap<IoKey, TypeIo>,
    by_src: HashMap<(String, String, String, String), TypeIo>,
    by_text_io: HashMap<(String, String), TypeIo>,
    type_io: HashMap<Oid, TypeIo, FastHash>,
    /// `type_io`'s I/O functions, to their types.
    io_procs: HashMap<Oid, Oid, FastHash>,
}

type IoKey = (Oid, Oid, Oid, Oid);
/// What [`BuiltinIos`] was built from: pg_proc and the built-in types.
type BuiltinKey = (Cat<PgProc>, Cat<PgType>);

fn io_key(t: &PgType) -> IoKey {
    (t.typinput, t.typoutput, t.typreceive, t.typsend)
}

/// The types of `typs` with native I/O, and those I/O functions' types.
/// `memo` keeps the built-in types' share (CREATE TABLE adds only user
/// types, so the 600 rows of pg_type aren't hashed again each time).
fn type_ios_of(
    typs: &Split<PgType>,
    procs: &[PgProc],
    proc_oid: &Ix<Oid>,
    memo: &Memo<BuiltinKey, std::sync::Arc<BuiltinIos>>,
    procs_cat: &Cat<PgProc>,
) -> TypeIos {
    // A user-defined type whose I/O functions are built-ins (citext's
    // are `textin` and friends) uses that built-in's I/O.
    let prosrc = |f: Oid| -> &str {
        match proc_oid.get(&f).map(|&i| &procs[i]) {
            Some(p) if p.prolang == INTERNAL_LANGUAGE_ID => p.prosrc.as_str(),
            _ => "",
        }
    };
    let src_key = |t: &PgType| {
        (
            prosrc(t.typinput).to_string(),
            prosrc(t.typoutput).to_string(),
            prosrc(t.typreceive).to_string(),
            prosrc(t.typsend).to_string(),
        )
    };
    let b = memo.get(
        |k| k.0.same(procs_cat) && k.1.same(&typs.sys),
        (procs_cat.clone(), typs.sys.clone()),
        || {
            let by_funcs: HashMap<_, TypeIo> = (typs.sys.iter())
                .filter_map(|t| Some((io_key(t), types::type_io(t.oid)?)))
                .collect();
            let by_src: HashMap<_, TypeIo> = (typs.sys.iter())
                .filter(|t| t.typtype == b'b')
                .filter_map(|t| Some((src_key(t), *by_funcs.get(&io_key(t))?)))
                .filter(|(k, _)| !k.0.is_empty() && !k.0.starts_with("array_"))
                .collect();
            // CREATE TYPE without RECEIVE/SEND (foreign_key's ri_ctext, LIKE = text):
            // match on the text I/O functions alone.
            let by_text_io = by_src
                .iter()
                .map(|(k, io)| ((k.0.clone(), k.1.clone()), *io))
                .collect();
            let type_io: HashMap<Oid, TypeIo, FastHash> = (typs.sys.iter())
                .filter_map(|t| Some((t.oid, *by_funcs.get(&io_key(t))?)))
                .collect();
            let io_procs = io_procs_of(typs.sys.iter(), &type_io);
            std::sync::Arc::new(BuiltinIos {
                by_funcs,
                by_src,
                by_text_io,
                type_io,
                io_procs,
            })
        },
    );
    let mut type_io = b.type_io.clone();
    for t in typs.user.iter() {
        let io = b.by_funcs.get(&io_key(t)).or_else(|| {
            (t.typtype == b'b')
                .then(|| {
                    let k = src_key(t);
                    b.by_src.get(&k).or_else(|| {
                        (k.2.is_empty() && k.3.is_empty())
                            .then(|| b.by_text_io.get(&(k.0, k.1)))
                            .flatten()
                    })
                })
                .flatten()
        });
        if let Some(io) = io {
            type_io.insert(t.oid, *io);
        }
    }
    let mut io_procs = b.io_procs.clone();
    io_procs.extend(io_procs_of(typs.user.iter(), &type_io));
    (type_io.into(), io_procs.into())
}

/// The I/O functions of those of `typs` in `type_io`, to their types.
fn io_procs_of<'a>(
    typs: impl Iterator<Item = &'a PgType>,
    type_io: &HashMap<Oid, TypeIo, FastHash>,
) -> HashMap<Oid, Oid, FastHash> {
    let mut io_procs = HashMap::default();
    for t in typs.filter(|t| type_io.contains_key(&t.oid)) {
        for f in [t.typinput, t.typoutput, t.typreceive, t.typsend] {
            io_procs.insert(f, t.oid);
        }
    }
    io_procs
}

/// Where `R`'s columns are in `desc`, and how many leading columns to
/// deform to get them all.
fn row_columns<R: Row>(desc: &[Attr], relname: &str) -> Result<(Vec<usize>, usize)> {
    let idx = R::COLUMNS
        .iter()
        .map(|&col| {
            desc.iter().position(|a| a.name == col).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column \"%s\" of relation \"%s\" does not exist", col, relname
                )
            })
        })
        .collect::<Result<Vec<usize>>>()?;
    let n = idx.iter().copied().max().unwrap_or(0) + 1;
    Ok((idx, n))
}

/// A tuple as `R`; `desc` = the prefix `row_columns` asked for; its
/// out-of-line values fetched through `toast`.
fn to_row<R: Row>(
    c: &Cluster,
    toast: &dyn storage::toast::ToastRels,
    t: &storage::HeapTuple,
    desc: &[Attr],
    idx: &[usize],
    relname: &str,
) -> Result<R> {
    let vals = t.deform(c, toast, desc)?;
    let picked: Vec<Option<Datum>> = idx.iter().map(|&i| vals[i].clone()).collect();
    let mut r = R::from_values(&picked).map_err(|col| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "unexpected null value in cached tuple for catalog %s column %s", relname, col
        )
    })?;
    r.set_xmin(t.xmin);
    Ok(r)
}

/// Read every visible row of a catalog. `desc` is its full descriptor;
/// tuples are deformed only up to the last column `R` uses. For a shared
/// catalog or one without a TOAST table: out-of-line values are fetched
/// through [`storage::toast::SharedCatalogs`].
fn read<R: Row>(c: &Cluster, loc: RelFileLocator, desc: &[Attr], relname: &str) -> Result<Vec<R>> {
    let shared = &storage::toast::SharedCatalogs;
    read_from(c, &Source::Latest, shared, loc, desc, relname)
}

/// [`read`] from `src`, out-of-line values fetched through `toast`.
fn read_from<R: Row>(
    c: &Cluster,
    src: &Source,
    toast: &dyn storage::toast::ToastRels,
    loc: RelFileLocator,
    desc: &[Attr],
    relname: &str,
) -> Result<Vec<R>> {
    let (idx, n) = row_columns::<R>(desc, relname)?;
    let mut out = Vec::new();
    for t in src.scan(c, loc)? {
        out.push(to_row(c, toast, &t?, &desc[..n], &idx, relname)?);
    }
    Ok(out)
}

/// Where catalog rows are read from: the latest committed ones, or the
/// ones a transaction sees with a snapshot.
pub(crate) enum Source<'a> {
    Latest,
    In(&'a storage::Transaction, storage::Snapshot),
    /// As a change being decoded saw them (logical decoding).
    Historic(std::sync::Arc<storage::logical::HistoricSnapshot>),
}

impl Source<'_> {
    /// [`Cluster::catalog_pin`] for `pg_class` rows read from here.
    fn pin(&self, c: &Cluster, db: Oid) -> storage::CatalogPin {
        c.catalog_pin(
            db,
            match self {
                Source::Latest => None,
                Source::In(_, snap) => Some(snap.xmin),
                Source::Historic(h) => Some(h.xmin),
            },
        )
    }

    fn scan<'c>(&'c self, c: &'c Cluster, loc: RelFileLocator) -> Result<storage::HeapScan<'c>> {
        Ok(match self {
            Source::Latest => c.scan(loc)?,
            Source::In(x, snap) => x.scan(loc, snap)?,
            Source::Historic(h) => c.scan_historic(loc, h.clone())?,
        })
    }
}

/// Whether `relid` is a shared catalog that [`CatalogSnapshot::reread_shared`]
/// rereads: pg_authid, pg_auth_members, pg_database, pg_tablespace,
/// pg_db_role_setting, pg_subscription.
pub fn is_reread_shared(relid: Oid) -> bool {
    matches!(relid, 1260 | 1261 | 1262 | 1213 | 2964 | 6100 | 6243)
}

/// Every visible row of catalog `R` in `src`, found and described by `s`.
fn read_all<R: Row>(c: &Cluster, src: &Source, s: &CatalogSnapshot) -> Result<Vec<R>> {
    let name = &s
        .rel(R::RELID)
        .ok_or_else(|| lookup_failed(R::RELID))?
        .relname;
    read_from(
        c,
        src,
        s,
        s.locator(c, R::RELID)?,
        &s.tuple_desc(R::RELID),
        name,
    )
}

/// Read the catalogs of `db` into `rows` (`database` already there): all
/// of them, or with `only = Some((base, ours))` just those that differ
/// between the two (pg_database included then).
fn fill(c: &Cluster, db: Db, rows: &mut Rows, only: Option<(&Rows, &Rows)>) -> Result<()> {
    fill_from(c, &Source::Latest, db, rows, only)
}

/// [`fill`] from `src`.
fn fill_from(
    c: &Cluster,
    src: &Source,
    db: Db,
    rows: &mut Rows,
    only: Option<(&Rows, &Rows)>,
) -> Result<()> {
    // Every field, so that a new one isn't forgotten here.
    let Rows {
        database: _,
        authid: _,
        auth_members: _,
        acls: _,
        namespace: _,
        class: _,
        attribute: _,
        typ: _,
        proc: _,
        aggregate: _,
        operator: _,
        cast: _,
        transform: _,
        attrdef: _,
        constraint: _,
        collation: _,
        conversion: _,
        am: _,
        opclass: _,
        opfamily: _,
        amop: _,
        amproc: _,
        db_role_setting: _,
        parameter_acl: _,
        language: _,
        inherits: _,
        partitioned_table: _,
        range: _,
        enums: _,
        ts_parser: _,
        ts_template: _,
        ts_dict: _,
        ts_config: _,
        ts_config_map: _,
        extension: _,
        rewrite: _,
        policy: _,
        statistic_ext: _,
        statistic: _,
        statext_data: _,
        event_trigger: _,
        default_acl: _,
        publication: _,
        publication_rel: _,
        publication_namespace: _,
        subscription: _,
        subscription_rel: _,
        fdw: _,
        foreign_server: _,
        user_mapping: _,
        foreign_table: _,
        trigger: _,
        index: _,
        sqlbody: _,
        identity_seqs: _,
        relmap_xid: _,
        record_types: _,
        libraries: _,
        pending_reindex: _,
        class_pin: _,
        catalog_btrees: _,
    } = rows;
    macro_rules! changed {
        ($f:ident) => {
            only.is_none_or(|(b, o)| b.$f != o.$f)
        };
    }
    let boot = |relid| bootstrap::desc(relid).expect("bootstrap catalog");
    let shared = &storage::toast::SharedCatalogs;
    if only.is_some() && changed!(database) {
        let loc = c.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)?;
        let desc = boot(bootstrap::PG_DATABASE);
        rows.database = read_from(c, src, shared, loc, &desc, "pg_database")?.into();
    }
    // pg_class and pg_attribute are mapped and have bootstrap
    // descriptors; every other catalog is found and described by them.
    let loc = |relid, name| c.locator(Some(db), relid, name, 0, 0);
    if changed!(class) {
        rows.class_pin = src.pin(c, db.oid);
        let desc = boot(bootstrap::PG_CLASS);
        let loc = loc(bootstrap::PG_CLASS, "pg_class")?;
        rows.class = read_from(c, src, shared, loc, &desc, "pg_class")?.into();
    }
    if changed!(attribute) {
        let desc = boot(bootstrap::PG_ATTRIBUTE);
        let loc = loc(bootstrap::PG_ATTRIBUTE, "pg_attribute")?;
        rows.attribute = read_from(c, src, shared, loc, &desc, "pg_attribute")?.into();
    }
    let s = CatalogSnapshot::new(
        db,
        Rows {
            database: rows.database.clone(),
            class: rows.class.clone(),
            attribute: rows.attribute.clone(),
            ..Rows::default()
        },
    );
    macro_rules! reload {
        ($($f:ident),* $(,)?) => {$(
            if changed!($f) {
                rows.$f = read_all(c, src, &s)?.into();
            }
        )*};
    }
    reload!(
        authid,
        auth_members,
        namespace,
        typ,
        proc,
        aggregate,
        operator,
        cast,
        transform,
        attrdef,
        constraint,
        collation,
        conversion,
        am,
        opclass,
        opfamily,
        amop,
        amproc,
        db_role_setting,
        parameter_acl,
        language,
        inherits,
        partitioned_table,
        range,
        enums,
        ts_parser,
        ts_template,
        ts_dict,
        ts_config,
        ts_config_map,
        extension,
        rewrite,
        policy,
        statistic_ext,
        event_trigger,
        default_acl,
        publication,
        publication_rel,
        publication_namespace,
        subscription_rel,
        fdw,
        foreign_server,
        user_mapping,
        foreign_table,
        trigger,
        index,
    );
    if changed!(acls) {
        rows.acls = acl::read_acls(c, src, &s, None)?.into();
    }
    if changed!(subscription) {
        rows.subscription = read_all(c, src, &s)?.into();
        rows.subscription.retain(|s| s.subdbid == db.oid);
    }
    if changed!(proc) || changed!(sqlbody) {
        rows.sqlbody = proc_ddl::read_sqlbodies(c, &s)?.into();
    }
    if changed!(identity_seqs) {
        rows.identity_seqs = sequence::read_identity_seqs(c, &s)?;
    }
    if changed!(statistic) {
        rows.statistic = statistic::read_statistics(c, &s)?;
    }
    if changed!(statext_data) {
        rows.statext_data = statistic::read_statext_data(c, &s)?;
    }
    Ok(())
}

/// The case mapping of a database's default collation.
/// Extension-API strict function `f` as the server calls it: arguments and
/// result converted (`ext::host`), the bytes shared.
pub fn ext_strict_support(f: ext::StrictFn) -> Support {
    Support::new(move |a| {
        ext::host::host_result(f(&ext::host::datums(a))).map(ext::host::host_datum)
    })
}

fn db_case_mode(d: &PgDatabase) -> types::CaseMode {
    match d.datlocprovider {
        b'i' => types::CaseMode::Full,
        b'b' => types::CaseMode::builtin(d.datlocale.as_deref()),
        _ => types::CaseMode::libc(&d.datctype),
    }
}

/// Stands for an access method of an extension (its handler is an
/// [`ext::Function::IndexAm`]) in [`CatalogSnapshot::am_kind`].
pub const EXT_AM_KIND: Oid = 9990;

/// TOAST reads find their TOAST table here (stock's `table_open` of
/// `va_toastrelid` through the relcache).
impl storage::toast::ToastRels for CatalogSnapshot {
    fn toast_rel(&self, c: &Cluster, toastrelid: Oid) -> Result<Option<storage::toast::ToastInfo>> {
        let Some(toast) = self.rel(toastrelid) else {
            return Ok(None);
        };
        let index = |i: &PgClass, ready, valid| -> Result<_> {
            Ok(storage::toast::ToastIndex {
                loc: self.locator(c, i.oid)?,
                name: i.relname.clone(),
                ready,
                valid,
            })
        };
        let mut indexes = Vec::new();
        for i in self.indexes_of(toastrelid) {
            if let Some(r) = self.rel(i.indexrelid) {
                indexes.push(index(r, i.indisready, i.indisvalid)?);
            }
        }
        // While the catalogs load, pg_index isn't read yet: the index is
        // `<name>_index` then (catalogs' TOAST tables are never renamed).
        if indexes.is_empty()
            && let Some(r) =
                self.rel_by_name(&format!("{}_index", toast.relname), toast.relnamespace)
        {
            indexes.push(index(r, true, true)?);
        }
        Ok(Some(storage::toast::ToastInfo {
            toastrelid,
            toast: self.locator(c, toastrelid)?,
            toast_name: toast.relname.clone(),
            tuple_target: None,
            compression: Vec::new(),
            indexes,
        }))
    }
}

impl CatalogSnapshot {
    /// Load the catalogs of database `dbname` from a data folder, with no
    /// extension libraries.
    pub fn load(c: &Cluster, dbname: &str) -> Result<CatalogSnapshot> {
        Self::load_with(c, dbname, Default::default())
    }

    /// [`Self::load`] with the extension libraries linked into the server.
    pub fn load_with(
        c: &Cluster,
        dbname: &str,
        libraries: std::sync::Arc<ext::Libraries>,
    ) -> Result<CatalogSnapshot> {
        let boot = |relid| bootstrap::desc(relid).expect("bootstrap catalog");
        let loc = c.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)?;
        let database: Vec<PgDatabase> = read(c, loc, &boot(bootstrap::PG_DATABASE), "pg_database")?;
        let me = database
            .iter()
            .find(|d| d.datname == dbname)
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_DATABASE,
                    "database \"%s\" does not exist", dbname
                )
            })?;
        let db = Db {
            oid: me.oid,
            tablespace: me.dattablespace,
        };
        let mut rows = Rows {
            database: database.into(),
            record_types: c.record_types.clone(),
            libraries,
            ..Rows::default()
        };
        fill(c, db, &mut rows, None)?;
        Ok(CatalogSnapshot::new(db, rows))
    }

    /// The catalogs of database `db` as logical decoding's historic
    /// snapshot `snap` sees them (the change being decoded's).
    pub fn load_historic(
        c: &Cluster,
        db: Oid,
        libraries: std::sync::Arc<ext::Libraries>,
        snap: std::sync::Arc<storage::logical::HistoricSnapshot>,
    ) -> Result<CatalogSnapshot> {
        let src = Source::Historic(snap);
        let boot = |relid| bootstrap::desc(relid).expect("bootstrap catalog");
        let loc = c.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)?;
        let desc = boot(bootstrap::PG_DATABASE);
        let shared = &storage::toast::SharedCatalogs;
        let database: Vec<PgDatabase> = read_from(c, &src, shared, loc, &desc, "pg_database")?;
        let me = database
            .iter()
            .find(|d| d.oid == db)
            .ok_or_else(|| lookup_failed(db))?;
        let db = Db {
            oid: me.oid,
            tablespace: me.dattablespace,
        };
        let mut rows = Rows {
            database: database.into(),
            record_types: c.record_types.clone(),
            libraries,
            ..Rows::default()
        };
        fill_from(c, &src, db, &mut rows, None)?;
        Ok(CatalogSnapshot::new(db, rows))
    }

    /// After DML on catalog `relid` (UPDATE pg_class ...): its rows as
    /// `x` now sees them, like stock's invalidation at the next command;
    /// `None` if the snapshot doesn't cache that catalog.
    // ponytail: derived data (ACLs, SQL bodies, identity sequences) isn't
    // reread; a commit of the change rereads it for other sessions.
    pub fn reread(&self, x: &storage::Transaction, relid: Oid) -> Result<Option<CatalogSnapshot>> {
        self.reread_where(x, |r, _| r == relid)
    }

    /// `self` (the catalogs procedural code left during a statement) with
    /// the catalogs the statement itself changed from `base` to `ours`,
    /// where `self` doesn't have that change, reread as `x` sees them: both
    /// sets of changes show (stock's command-counter invalidations).
    /// Derived data as in [`Self::reread`].
    pub fn reread_changed(
        &self,
        x: &storage::Transaction,
        base: &CatalogSnapshot,
        ours: &CatalogSnapshot,
    ) -> Result<CatalogSnapshot> {
        let (b, o) = (&base.rows, &ours.rows);
        let s = self.reread_where(x, |_, changed| changed(b, o))?;
        Ok(s.unwrap_or_else(|| CatalogSnapshot::new(self.db, self.rows.clone())))
    }

    /// [`Self::reread`] of the catalogs `want(relid, changed)` picks;
    /// `changed(base, ours)`: whether `ours` changed that catalog from
    /// `base` and `self`'s differs from `ours`.
    fn reread_where(
        &self,
        x: &storage::Transaction,
        want: impl Fn(Oid, &dyn Fn(&Rows, &Rows) -> bool) -> bool,
    ) -> Result<Option<CatalogSnapshot>> {
        fn relid_of<C: cat::RowsOf<R: Row>>(_: &C) -> Oid {
            C::R::RELID
        }
        fn get_in<C: cat::RowsOf<R: Row>>(
            x: &storage::Transaction,
            snap: &storage::Snapshot,
            s: &CatalogSnapshot,
            _: &C,
        ) -> Result<Vec<C::R>> {
            get_rows(x, snap, s)
        }
        fn get_rows<R: Row>(
            x: &storage::Transaction,
            snap: &storage::Snapshot,
            s: &CatalogSnapshot,
        ) -> Result<Vec<R>> {
            let c = x.cluster();
            let desc = s.tuple_desc(R::RELID);
            let relname = &s
                .rel(R::RELID)
                .ok_or_else(|| lookup_failed(R::RELID))?
                .relname;
            let (idx, n) = row_columns::<R>(&desc, relname)?;
            let mut out = Vec::new();
            for t in x.scan(s.locator(c, R::RELID)?, snap)? {
                out.push(to_row(c, s, &t?, &desc[..n], &idx, relname)?);
            }
            Ok(out)
        }
        // the running command's own writes too: stock applies their
        // invalidations at its CommandCounterIncrement, before the next
        // command plans
        let mut snap = x.snapshot();
        snap.curcid = snap.curcid.saturating_add(1);
        let mut rows = self.rows.clone();
        let mut hit = false;
        macro_rules! reread {
            ($($f:ident),* $(,)?) => {$(
                if want(relid_of(&rows.$f), &|b: &Rows, o: &Rows| {
                    b.$f != o.$f && self.rows.$f != o.$f
                }) {
                    if relid_of(&rows.$f) == PgClass::RELID {
                        rows.class_pin = x.cluster().catalog_pin(self.db.oid, Some(snap.xmin));
                    }
                    rows.$f = get_in(x, &snap, self, &rows.$f)?.into();
                    hit = true;
                }
            )*};
        }
        reread!(
            database,
            class,
            attribute,
            authid,
            auth_members,
            namespace,
            typ,
            proc,
            aggregate,
            operator,
            cast,
            transform,
            attrdef,
            constraint,
            collation,
            conversion,
            am,
            opclass,
            opfamily,
            amop,
            amproc,
            db_role_setting,
            parameter_acl,
            language,
            inherits,
            partitioned_table,
            range,
            enums,
            ts_parser,
            ts_template,
            ts_dict,
            ts_config,
            ts_config_map,
            extension,
            rewrite,
            policy,
            statistic_ext,
            event_trigger,
            default_acl,
            publication,
            publication_rel,
            publication_namespace,
            subscription_rel,
            fdw,
            foreign_server,
            user_mapping,
            foreign_table,
            trigger,
            index,
        );
        let c = x.cluster();
        if want(PG_STATISTIC_RELID, &|b, o| {
            b.statistic != o.statistic && self.rows.statistic != o.statistic
        }) {
            let scan = x.scan(self.locator(c, PG_STATISTIC_RELID)?, &snap)?;
            rows.statistic = statistic::scan_statistics(c, self, scan)?;
            hit = true;
        }
        if want(PG_STATISTIC_EXT_DATA, &|b, o| {
            b.statext_data != o.statext_data && self.rows.statext_data != o.statext_data
        }) {
            let scan = x.scan(self.locator(c, PG_STATISTIC_EXT_DATA)?, &snap)?;
            rows.statext_data = statistic::scan_statext_data(c, self, scan)?;
            hit = true;
        }
        Ok(hit.then(|| CatalogSnapshot::new(self.db, rows)))
    }

    /// `self` after in-place updates in database `db` of `rows` ((catalog,
    /// oid), [`storage::Transaction::take_inplace`]): those `pg_class` (if
    /// `self` is `db`'s) and `pg_database` rows reread as `x` sees them
    /// after its current command, or as committed if `x` is `None`;
    /// `None` if none differ. Rows `self` lacks stay out.
    // matches src/backend/access/heap/heapam.c heap_inplace_update_and_unlock
    // (AtInplace_Inval: the invalidation goes out at once, so the change
    // neither waits for nor goes away with the transaction)
    pub fn reread_inplace(
        &self,
        c: &Cluster,
        x: Option<&storage::Transaction>,
        db: Oid,
        rows: &[(Oid, Oid)],
    ) -> Result<Option<CatalogSnapshot>> {
        /// The rows of `oids` that differ from `have`'s.
        fn fresh<'h, R: Row + PartialEq + 'h>(
            s: &CatalogSnapshot,
            c: &Cluster,
            x: Option<&storage::Transaction>,
            have: impl IntoIterator<Item = &'h R> + Copy,
            oids: &[Oid],
            key: fn(&R) -> Oid,
        ) -> Result<Vec<R>> {
            let mut out = Vec::new();
            if oids.is_empty() {
                return Ok(out);
            }
            let desc = s.tuple_desc(R::RELID);
            let relname = s.rel(R::RELID).map_or("", |r| r.relname.as_str());
            let (idx, n) = row_columns::<R>(&desc, relname)?;
            let loc = s.locator(c, R::RELID)?;
            // `key` is the oid: look the rows up by the oid index
            if let Some(x) = x {
                let mut snap = x.snapshot();
                snap.curcid = snap.curcid.saturating_add(1);
                for &o in oids {
                    for (_, r, _) in s.scan_rows_oid::<R>(x, &snap, loc, o)? {
                        if have.into_iter().any(|h| key(h) == key(&r) && *h != r) {
                            out.push(r);
                        }
                    }
                }
                return Ok(out);
            }
            let oid_col = desc.iter().position(|a| a.name == "oid");
            if let Some(ix) = oid_col.and_then(|i| s.index_on(R::RELID, &[i as i16 + 1])) {
                let bt = s.btree(c, ix)?;
                for &o in oids {
                    let tids = ddl::index_tids(c, &bt, &[o])?;
                    for t in c.fetch_latest(loc, &tids)? {
                        let r: R = to_row(c, s, &t, &desc[..n], &idx, relname)?;
                        if key(&r) == o && have.into_iter().any(|h| key(h) == o && *h != r) {
                            out.push(r);
                        }
                    }
                }
                return Ok(out);
            }
            for t in c.scan(loc)? {
                let r: R = to_row(c, s, &t?, &desc[..n], &idx, relname)?;
                if oids.contains(&key(&r)) && have.into_iter().any(|h| key(h) == key(&r) && *h != r)
                {
                    out.push(r);
                }
            }
            Ok(out)
        }
        let pick =
            |rel: Oid| -> Vec<Oid> { (rows.iter().filter(|r| r.0 == rel).map(|r| r.1)).collect() };
        let class = match self.db.oid == db {
            true => pick(PgClass::RELID),
            false => Vec::new(),
        };
        let class = fresh(self, c, x, &self.rows.class, &class, |r| r.oid)?;
        let dbs = pick(PgDatabase::RELID);
        let dbs = fresh(self, c, x, &self.rows.database, &dbs, |r| r.oid)?;
        if class.is_empty() && dbs.is_empty() {
            return Ok(None);
        }
        let mut new = self.rows.clone();
        new.class.swap_in(class);
        tablecmds::swap_in(&mut new.database, dbs, |r| r.oid);
        Ok(Some(CatalogSnapshot::new(self.db, new)))
    }

    /// The catalogs after a DDL commit when someone else's DDL committed
    /// since ours started: `self` (the latest published snapshot) with
    /// fresh copies of the catalogs our transaction changed, i.e. those
    /// that differ between `base` (what it started from) and `ours`.
    /// Like stock's invalidation messages (inval.c), only what changed is
    /// reread; the caller holds off other DDL commits meanwhile.
    pub fn merge(
        &self,
        c: &Cluster,
        base: &CatalogSnapshot,
        ours: &CatalogSnapshot,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        fill(c, self.db, &mut rows, Some((&base.rows, &ours.rows)))?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `self` after a commit that changed shared catalogs: pg_database,
    /// pg_authid, pg_auth_members, pg_db_role_setting, pg_subscription
    /// and the database and tablespace ACLs reread as committed, or as
    /// `x` (the committing transaction, before its commit) sees them with
    /// a new snapshot, plus, with `changed = Some((base, ours))` (the
    /// committing transaction's, in this database), the catalogs it
    /// changed ([`Self::merge`]; as committed only). `None` if this
    /// database is gone.
    // matches src/backend/utils/cache/inval.c: a shared catalog's
    // invalidations reach the backends of every database
    pub fn reread_shared(
        &self,
        c: &Cluster,
        x: Option<&storage::Transaction>,
        changed: Option<(&CatalogSnapshot, &CatalogSnapshot)>,
    ) -> Result<Option<CatalogSnapshot>> {
        const SHARED_ACLS: &[Oid] = &[PgDatabase::RELID, PG_TABLESPACE_RELID, PG_PARAMETER_ACL];
        debug_assert!(x.is_none() || changed.is_none());
        let src = match x {
            // its own writes so far too (curcid as in `reread_where`)
            Some(x) => {
                let mut snap = x.unregistered_snapshot();
                snap.curcid = snap.curcid.saturating_add(1);
                Source::In(x, snap)
            }
            None => Source::Latest,
        };
        let mut rows = self.rows.clone();
        if let Some((b, o)) = changed {
            fill(c, self.db, &mut rows, Some((&b.rows, &o.rows)))?;
        }
        let desc = bootstrap::desc(bootstrap::PG_DATABASE).expect("bootstrap catalog");
        let loc = c.locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)?;
        rows.database = read_from(c, &src, self, loc, &desc, "pg_database")?.into();
        let Some(me) = rows.database.iter().find(|d| d.oid == self.db.oid) else {
            return Ok(None);
        };
        let db = Db {
            oid: me.oid,
            tablespace: me.dattablespace,
        };
        // shared catalogs: found and described the same in every database
        rows.authid = read_all(c, &src, self)?.into();
        rows.auth_members = read_all(c, &src, self)?.into();
        rows.db_role_setting = read_all(c, &src, self)?.into();
        rows.parameter_acl = read_all(c, &src, self)?.into();
        rows.subscription = read_all(c, &src, self)?.into();
        rows.subscription.retain(|s| s.subdbid == db.oid);
        rows.acls.retain(|k, _| !SHARED_ACLS.contains(&k.0));
        rows.acls
            .extend(acl::read_acls(c, &src, self, Some(SHARED_ACLS))?);
        Ok(Some(CatalogSnapshot::new(db, rows)))
    }

    /// Index `rows`. The indexes are cached with each catalog's rows
    /// ([`Cat`]), so only the catalogs changed since the snapshot `rows`
    /// came from are sorted and indexed again.
    pub fn new(db: Db, mut rows: Rows) -> CatalogSnapshot {
        // The orders syscache lists come in (their index order); a catalog
        // with cached indexes is sorted already.
        for part in [&mut rows.attribute.sys, &mut rows.attribute.user] {
            if part.has_index() {
                continue;
            }
            part.sort_by_key(|a| (a.attrelid, a.attnum));
            // two versions of one row read (P1-393)
            #[cfg(debug_assertions)]
            {
                let dup = (part.windows(2))
                    .find(|w| (w[0].attrelid, w[0].attnum) == (w[1].attrelid, w[1].attnum));
                assert!(
                    dup.is_none(),
                    "duplicate pg_attribute row {:?}",
                    dup.map(|w| (w[0].attrelid, w[0].attnum))
                );
            }
        }
        #[cfg(debug_assertions)]
        {
            let unique = |oids: Vec<Oid>| {
                oids.len() == oids.iter().collect::<std::collections::HashSet<_>>().len()
            };
            assert!(
                rows.class.user.has_index() || unique(rows.class.iter().map(|c| c.oid).collect()),
                "duplicate pg_class row"
            );
            assert!(
                rows.authid.has_index() || unique(rows.authid.iter().map(|a| a.oid).collect()),
                "duplicate pg_authid row"
            );
        }
        if !rows.proc.has_index() {
            // oidvector sorts by length first (btoidvectorcmp).
            rows.proc.sort_by(|a, b| {
                (a.proname.cmp(&b.proname))
                    .then(a.proargtypes.len().cmp(&b.proargtypes.len()))
                    .then_with(|| a.proargtypes.cmp(&b.proargtypes))
                    .then(a.pronamespace.cmp(&b.pronamespace))
            });
        }
        if !rows.operator.has_index() {
            rows.operator.sort_by(|a, b| {
                let key = |o: &PgOperator| (o.oprleft, o.oprright, o.oprnamespace);
                a.oprname.cmp(&b.oprname).then(key(a).cmp(&key(b)))
            });
        }
        for part in [&mut rows.index.sys, &mut rows.index.user] {
            if !part.has_index() {
                part.sort_by_key(|i| i.indexrelid);
            }
        }
        let r = &rows;

        // Built-in function registry, kept with pg_proc's indexes for the
        // database facts it depends on.
        let this_db = r.database.iter().find(|d| d.oid == db.oid);
        let ext_db = ext::Database {
            case_mode: ext::host::case_mode(this_db.map_or(types::CaseMode::C, db_case_mode)),
            libc_collate: this_db.is_some_and(|d| {
                d.datlocprovider == b'c' && types::libc_collate::has_collate(&d.datcollate)
            }),
        };
        // SQL_ASCII: a byte is a character (P1-350f)
        let sql_ascii =
            this_db.is_some_and(|d| types::mb::encoding_name(d.encoding) == "SQL_ASCII");
        let (proc_oid, proc_name, natives, builtin_ios) = r.proc.indexed(|v| {
            (
                ix(v, |p| p.oid),
                multi(v, |p| p.proname.clone()),
                std::sync::Arc::new(Memo::default()),
                std::sync::Arc::new(Memo::default()),
            )
        });
        let (builtins, ext_strict, ext_am) = natives.get(
            |k: &(ext::Database, bool, std::sync::Arc<ext::Libraries>)| {
                k.0 == ext_db && k.1 == sql_ascii && std::sync::Arc::ptr_eq(&k.2, &r.libraries)
            },
            (ext_db, sql_ascii, r.libraries.clone()),
            || natives_of(&r.proc, ext_db, sql_ascii, &r.libraries),
        );
        let ((sys_oid, sys_name, _), (user_oid, user_name, ios)) = split_ix(&r.typ, |v| {
            (
                ix(v, |t| t.oid),
                ix(v, |t| name_key(&t.typname, t.typnamespace)),
                std::sync::Arc::new(Memo::default()),
            )
        });
        let (type_oid, type_name_nsp) = ((sys_oid, user_oid), (sys_name, user_name));
        // kept with the user types; depends on pg_proc and the system types too
        let (type_io, io_procs) = ios.get(
            |k: &BuiltinKey| k.0.same(&r.proc) && k.1.same(&r.typ.sys),
            (r.proc.clone(), r.typ.sys.clone()),
            || type_ios_of(&r.typ, &r.proc, &proc_oid, &builtin_ios, &r.proc),
        );
        let (database_oid, database_name) =
            (r.database).indexed(|v| (ix(v, |d| d.oid), ix(v, |d| d.datname.clone())));
        let (auth_oid, auth_name) =
            (r.authid).indexed(|v| (ix(v, |a| a.oid), ix(v, |a| a.rolname.clone())));
        let (nsp_oid, nsp_name) =
            (r.namespace).indexed(|v| (ix(v, |n| n.oid), ix(v, |n| n.nspname.clone())));
        let (rel_sys, rel_user) = split_ix(&r.class, |v| {
            (
                ix(v, |c| c.oid),
                ix(v, |c| name_key(&c.relname, c.relnamespace)),
            )
        });
        let (rel_oid, rel_name_nsp) = ((rel_sys.0, rel_user.0), (rel_sys.1, rel_user.1));
        let (oper_oid, oper_name, oper_key) = r.operator.indexed(|v| {
            (
                ix(v, |o| o.oid),
                multi(v, |o| o.oprname.clone()),
                ix(v, |o| {
                    (o.oprname.clone(), o.oprleft, o.oprright, o.oprnamespace)
                }),
            )
        });
        let (con_sys, con_user) = split_ix(&r.constraint, |v| {
            (ix(v, |c| c.oid), multi(v, |c| c.conrelid))
        });
        let (con_oid, con_rel) = ((con_sys.0, con_user.0), (con_sys.1, con_user.1));
        let (inh_parent, inh_rel) =
            (r.inherits).indexed(|v| (multi(v, |i| i.inhparent), multi(v, |i| i.inhrelid)));
        let (rng_type, rng_multi) =
            (r.range).indexed(|v| (ix(v, |g| g.rngtypid), ix(v, |g| g.rngmultitypid)));
        let (enum_oid, enum_type) = r.enums.indexed(|v| {
            let mut m = multi(v, |e| e.enumtypid);
            for l in std::sync::Arc::get_mut(&mut m).expect("new").values_mut() {
                l.sort_by(|&a, &b| v[a].enumsortorder.total_cmp(&v[b].enumsortorder));
            }
            (ix(v, |e| e.oid), m)
        });
        let (trig_oid, trig_rel) =
            (r.trigger).indexed(|v| (ix(v, |t| t.oid), multi(v, |t| t.tgrelid)));
        let (ind_sys, ind_user) = split_ix(&r.index, |v| {
            (ix(v, |i| i.indexrelid), multi(v, |i| i.indrelid))
        });
        let (ind_oid, ind_rel) = ((ind_sys.0, ind_user.0), (ind_sys.1, ind_user.1));
        let (coll_oid, coll_key) = r.collation.indexed(|v| {
            (
                ix(v, |c| c.oid),
                ix(v, |c| (c.collname.clone(), c.collencoding, c.collnamespace)),
            )
        });
        let (am_oid, am_name) = (r.am).indexed(|v| (ix(v, |a| a.oid), ix(v, |a| a.amname.clone())));
        let (opc_oid, opc_key) = r.opclass.indexed(|v| {
            (
                ix(v, |o| o.oid),
                ix(v, |o| (o.opcmethod, o.opcname.clone(), o.opcnamespace)),
            )
        });
        let (opf_oid, opf_key) = r.opfamily.indexed(|v| {
            (
                ix(v, |o| o.oid),
                ix(v, |o| (o.opfmethod, o.opfname.clone(), o.opfnamespace)),
            )
        });
        let (amop_strategy, amop_opr) = r.amop.indexed(|v| {
            (
                ix(v, |a| {
                    (
                        a.amopfamily,
                        a.amoplefttype,
                        a.amoprighttype,
                        a.amopstrategy,
                    )
                }),
                multi(v, |a| a.amopopr),
            )
        });

        let att_ix = |c: &Cat<PgAttribute>| {
            c.indexed(|v| {
                let virt = v.iter().any(|a| a.attgenerated == b'v');
                (multi(v, |a| a.attrelid), virt)
            })
        };
        let (att_sys, att_user) = (att_ix(&r.attribute.sys), att_ix(&r.attribute.user));
        // sequences dropped since
        let have = |s: &&(Oid, Oid, i16)| get_split(&r.class, &rel_oid, s.0).is_some();
        let identity_seqs = (!r.identity_seqs.iter().all(|s| have(&s)))
            .then(|| r.identity_seqs.iter().filter(have).copied().collect());
        let mut snap = CatalogSnapshot {
            db,
            spc_costs: std::sync::OnceLock::new(),
            unpopulated: std::sync::OnceLock::new(),
            spc_dirty: false.into(),
            btrees: Default::default(),
            derived: Default::default(),
            database_oid,
            database_name,
            auth_oid,
            auth_name,
            nsp_oid,
            nsp_name,
            rel_oid,
            rel_name_nsp,
            att_rel: (att_sys.0, att_user.0),
            has_virtual: att_sys.1 || att_user.1,
            type_oid,
            type_name_nsp,
            proc_oid,
            proc_name,
            agg_fn: r.aggregate.indexed(|v| ix(v, |a| a.aggfnoid)),
            oper_oid,
            oper_name,
            oper_key,
            cast_key: r.cast.indexed(|v| ix(v, |c| (c.castsource, c.casttarget))),
            attrdef_key: r.attrdef.indexed(|v| ix(v, |d| (d.adrelid, d.adnum))),
            con_oid,
            con_rel,
            inh_parent,
            inh_rel,
            part_rel: (r.partitioned_table).indexed(|v| ix(v, |p| p.partrelid)),
            rng_type,
            rng_multi,
            enum_oid,
            enum_type,
            rule_rel: r.rewrite.indexed(|v| multi(v, |w| w.ev_class)),
            pol_rel: r.policy.indexed(|v| multi(v, |p| p.polrelid)),
            trig_oid,
            trig_rel,
            ind_oid,
            ind_rel,
            coll_oid,
            coll_key,
            am_oid,
            am_name,
            opc_oid,
            opc_key,
            opf_oid,
            opf_key,
            amop_strategy,
            amop_opr,
            amproc_num: r.amproc.indexed(|v| {
                ix(v, |a| {
                    (
                        a.amprocfamily,
                        a.amproclefttype,
                        a.amprocrighttype,
                        a.amprocnum,
                    )
                })
            }),
            builtins,
            ext_strict,
            ext_am,
            type_io,
            io_procs,
            ts: Default::default(),
            record_dir: Default::default(),
            omit_detached: false,
            nodetached: Default::default(),
            rows,
        };
        if let Some(v) = identity_seqs {
            snap.rows.identity_seqs = v;
        }
        snap
    }

    /// The catalogs as a statement with snapshot `snap` sees them: a
    /// partition whose pending detach committed before `snap` was taken
    /// is no longer its parent's (pg_inherits.c
    /// find_inheritance_children_extended's `omit_detached` with the
    /// active snapshot; partdesc.c RelationGetPartitionDesc). `self` when
    /// nothing is pending or every pending detach is still running for
    /// `snap`.
    // ponytail: all pending detaches are left out together once one is
    // visible (stock decides per pg_inherits row); only one per parent
    // can exist, so this differs only for two parents at once. Also, stock
    // routes REPEATABLE READ inserts into a pending partition whatever the
    // snapshot (execPartition.c); a snapshot newer than the mark doesn't here.
    pub fn for_snapshot(
        self: &std::sync::Arc<Self>,
        c: &Cluster,
        snap: &storage::Snapshot,
    ) -> std::sync::Arc<CatalogSnapshot> {
        (self.nodetached_for(c, snap).cloned()).unwrap_or_else(|| self.clone())
    }

    /// [`Self::for_snapshot`]'s other catalogs, if not `self`.
    pub fn nodetached_for(
        &self,
        c: &Cluster,
        snap: &storage::Snapshot,
    ) -> Option<&std::sync::Arc<CatalogSnapshot>> {
        let visible = (self.rows.inherits.iter())
            .any(|i| i.inhdetachpending && !snap.xid_in_snapshot(c, i.xmin));
        if self.omit_detached || !visible {
            return None;
        }
        Some(self.nodetached.get_or_init(|| {
            let mut s = CatalogSnapshot::new(self.db, self.rows.clone());
            s.omit_detached = true;
            std::sync::Arc::new(s)
        }))
    }

    /// The pg_inherits row of `child` under `parent` if its detach is
    /// pending (`PartitionHasPendingDetach`), whatever the snapshot.
    pub fn pending_detach(&self, child: Oid) -> Option<&PgInherits> {
        list(&self.rows.inherits, &self.inh_rel, &child).find(|i| i.inhdetachpending)
    }

    /// Where a relation's files are (`RelationInitPhysicalAddr`).
    pub fn locator(&self, c: &Cluster, relid: Oid) -> Result<RelFileLocator> {
        let r = self.rel(relid).ok_or_else(|| lookup_failed(relid))?;
        let db = (!r.relisshared).then_some(self.db);
        let node = match r.relfilenode {
            0 => c.pending_relmap(self.rows.relmap_xid, relid).unwrap_or(0),
            n => n,
        };
        let mut loc = c.locator(db, r.oid, &r.relname, node, r.reltablespace)?;
        if r.relpersistence == b't' {
            loc.backend = self.temp_backend(r.relnamespace);
        }
        Ok(loc)
    }

    /// [`CatalogSnapshot::locator`] of a catalog about to be written:
    /// RowExclusiveLock on it first (`table_open(..., RowExclusiveLock)`),
    /// so a rewrite of the catalog (VACUUM FULL, CLUSTER) can't run
    /// meanwhile. Every catalog row write goes through here.
    // ponytail: held to transaction end; stock releases it at table_close
    // because its rewrite copies uncommitted rows with their xmin
    // (heapam_relation_copy_for_cluster) and ours copies only visible
    // ones, so our VACUUM FULL of a catalog waits for open DDL
    // transactions. Copy raw tuples to drop the hold.
    pub fn write_locator(&self, x: &storage::Transaction, relid: Oid) -> Result<RelFileLocator> {
        let r = self.rel(relid).ok_or_else(|| lookup_failed(relid))?;
        let db = if r.relisshared { 0 } else { self.db.oid };
        x.lock_relation(db, relid, storage::lmgr::ROW_EXCLUSIVE)?;
        let loc = self.locator(x.cluster(), relid)?;
        self.open_toast(x, loc, relid)?;
        Ok(loc)
    }

    /// Tell `x` where heap `relid` (stored at `loc`) keeps its out-of-line
    /// values and how its columns compress, from this snapshot: what stock
    /// reads off the relcache entry (`reltoastrelid`, the TOAST relation
    /// and its indexes, `attcompression`, `toast_tuple_target`). Every
    /// writer of a heap with possibly big values calls it after opening the
    /// relation; without it values stay inline.
    pub fn open_toast(
        &self,
        x: &storage::Transaction,
        loc: RelFileLocator,
        relid: Oid,
    ) -> Result<()> {
        let info = match self.rel(relid) {
            Some(r) if r.reltoastrelid != 0 => self.toast_info(x.cluster(), r)?,
            _ => None,
        };
        x.set_toast(loc, info);
        Ok(())
    }

    fn toast_info(&self, c: &Cluster, heap: &PgClass) -> Result<Option<storage::toast::ToastInfo>> {
        use storage::toast::ToastRels;
        let Some(mut info) = self.toast_rel(c, heap.reltoastrelid)? else {
            return Ok(None);
        };
        info.tuple_target = (heap.reloptions.iter().flatten())
            .find_map(|o| o.strip_prefix("toast_tuple_target=")?.parse().ok());
        info.compression = (self.columns(heap.oid).iter())
            .map(|a| a.attcompression)
            .collect();
        Ok(Some(info))
    }

    /// The proc number whose temporary namespace `nsp` is (`pg_temp_N` or
    /// `pg_toast_temp_N`; `GetTempNamespaceProcNumber`).
    pub fn temp_backend(&self, nsp: Oid) -> Option<u32> {
        let n = &self.namespace(nsp)?.nspname;
        let n = n
            .strip_prefix("pg_temp_")
            .or_else(|| n.strip_prefix("pg_toast_temp_"))?;
        n.parse().ok()
    }

    /// The storage tuple descriptor: one entry per `attnum` 1..=relnatts,
    /// dropped columns included (old tuples still hold them).
    pub fn tuple_desc(&self, relid: Oid) -> Vec<Attr> {
        self.columns(relid).iter().map(|a| a.attr()).collect()
    }

    /// [`Self::tuple_desc`] built once per snapshot (relcache's `rd_att`):
    /// executor startup asks for it per statement.
    pub fn tuple_desc_shared(&self, relid: Oid) -> std::sync::Arc<[Attr]> {
        struct Desc(std::sync::Arc<[Attr]>);
        let d = self.rel_derived(relid, || Ok(Desc(self.tuple_desc(relid).into())));
        d.map_or_else(|_| self.tuple_desc(relid).into(), |d| d.0.clone())
    }

    // --- syscache lookups ---

    pub fn database(&self, oid: Oid) -> Option<&PgDatabase> {
        get(&self.rows.database, &self.database_oid, &oid)
    }
    pub fn database_by_name(&self, name: &str) -> Option<&PgDatabase> {
        get(&self.rows.database, &self.database_name, name)
    }
    /// AUTHOID
    pub fn authid(&self, oid: Oid) -> Option<&PgAuthid> {
        get(&self.rows.authid, &self.auth_oid, &oid)
    }
    /// AUTHNAME
    pub fn authid_by_name(&self, name: &str) -> Option<&PgAuthid> {
        get(&self.rows.authid, &self.auth_name, name)
    }
    /// NAMESPACEOID
    pub fn namespace(&self, oid: Oid) -> Option<&PgNamespace> {
        get(&self.rows.namespace, &self.nsp_oid, &oid)
    }
    /// NAMESPACENAME (`get_namespace_oid` with `missing_ok`).
    pub fn namespace_by_name(&self, name: &str) -> Option<&PgNamespace> {
        get(&self.rows.namespace, &self.nsp_name, name)
    }
    /// RELOID
    pub fn rel(&self, oid: Oid) -> Option<&PgClass> {
        get_split(&self.rows.class, &self.rel_oid, oid)
    }
    /// RELNAMENSP (`get_relname_relid`).
    pub fn rel_by_name(&self, name: &str, nsp: Oid) -> Option<&PgClass> {
        let is = |r: &&PgClass| r.relname == name && r.relnamespace == nsp;
        by_name_split(
            &self.rows.class,
            &self.rel_name_nsp,
            name_key(name, nsp),
            is,
        )
    }
    /// All `pg_attribute` rows of a relation by `attnum`, system columns
    /// (negative `attnum`) first.
    pub fn attributes(&self, relid: Oid) -> &[PgAttribute] {
        let (rows, ix) = match Attrs::is_sys(relid) {
            true => (&self.rows.attribute.sys, &self.att_rel.0),
            false => (&self.rows.attribute.user, &self.att_rel.1),
        };
        match ix.get(&relid) {
            Some(v) => &rows[v[0]..v[0] + v.len()],
            None => &[],
        }
    }
    /// The user columns (`attnum > 0`), dropped ones included.
    pub fn columns(&self, relid: Oid) -> &[PgAttribute] {
        let all = self.attributes(relid);
        &all[all.partition_point(|a| a.attnum <= 0)..]
    }
    /// ATTNUM
    pub fn attribute(&self, relid: Oid, attnum: i16) -> Option<&PgAttribute> {
        self.attributes(relid).iter().find(|a| a.attnum == attnum)
    }
    /// ATTNAME
    pub fn attribute_by_name(&self, relid: Oid, name: &str) -> Option<&PgAttribute> {
        self.attributes(relid).iter().find(|a| a.attname == name)
    }
    /// A column's default (`pg_attrdef` by `adrelid, adnum`).
    pub fn attrdef(&self, relid: Oid, attnum: i16) -> Option<&PgAttrdef> {
        get(&self.rows.attrdef, &self.attrdef_key, &(relid, attnum))
    }
    /// TYPEOID
    pub fn typ(&self, oid: Oid) -> Option<&PgType> {
        get_split(&self.rows.typ, &self.type_oid, oid)
    }
    /// TYPENAMENSP
    pub fn typ_by_name(&self, name: &str, nsp: Oid) -> Option<&PgType> {
        let is = |r: &&PgType| r.typname == name && r.typnamespace == nsp;
        by_name_split(&self.rows.typ, &self.type_name_nsp, name_key(name, nsp), is)
    }
    /// RANGETYPE
    pub fn range(&self, rngtypid: Oid) -> Option<&PgRange> {
        get(&self.rows.range, &self.rng_type, &rngtypid)
    }
    /// RANGEMULTIRANGE
    pub fn range_by_multirange(&self, multitypid: Oid) -> Option<&PgRange> {
        get(&self.rows.range, &self.rng_multi, &multitypid)
    }
    /// `get_range_subtype`: 0 if not a range type.
    pub fn get_range_subtype(&self, rngtypid: Oid) -> Oid {
        self.range(rngtypid).map_or(0, |r| r.rngsubtype)
    }
    /// `get_range_multirange`: 0 if none.
    pub fn get_range_multirange(&self, rngtypid: Oid) -> Oid {
        self.range(rngtypid).map_or(0, |r| r.rngmultitypid)
    }
    /// `get_multirange_range`: 0 if not a multirange type.
    pub fn get_multirange_range(&self, multi: Oid) -> Oid {
        self.range_by_multirange(multi).map_or(0, |r| r.rngtypid)
    }
    /// ENUMOID
    pub fn enum_by_oid(&self, oid: Oid) -> Option<&PgEnum> {
        get(&self.rows.enums, &self.enum_oid, &oid)
    }
    /// ENUMTYPOIDNAME list by type, in sort order.
    pub fn enums_of(&self, typ: Oid) -> impl Iterator<Item = &PgEnum> {
        list(&self.rows.enums, &self.enum_type, &typ)
    }
    /// PROCOID
    pub fn proc(&self, oid: Oid) -> Option<&PgProc> {
        get(&self.rows.proc, &self.proc_oid, &oid)
    }
    /// PROCNAMEARGSNSP list by name only, in index order.
    pub fn procs_named(&self, name: &str) -> impl Iterator<Item = &PgProc> {
        list(&self.rows.proc, &self.proc_name, name)
    }
    /// AGGFNOID
    pub fn aggregate(&self, aggfnoid: Oid) -> Option<&PgAggregate> {
        get(&self.rows.aggregate, &self.agg_fn, &aggfnoid)
    }
    /// OPEROID
    pub fn oper(&self, oid: Oid) -> Option<&PgOperator> {
        get(&self.rows.operator, &self.oper_oid, &oid)
    }
    /// OPERNAMENSP
    pub fn oper_by_key(&self, name: &str, left: Oid, right: Oid, nsp: Oid) -> Option<&PgOperator> {
        let key = (name.to_owned(), left, right, nsp);
        get(&self.rows.operator, &self.oper_key, &key)
    }
    /// OPERNAMENSP list by name only, in index order.
    pub fn opers_named(&self, name: &str) -> impl Iterator<Item = &PgOperator> {
        list(&self.rows.operator, &self.oper_name, name)
    }
    /// TRFOID
    pub fn transform(&self, oid: Oid) -> Option<&PgTransform> {
        self.rows.transform.iter().find(|t| t.oid == oid)
    }
    /// TRFTYPELANG
    pub fn transform_by_type_lang(&self, typ: Oid, lang: Oid) -> Option<&PgTransform> {
        (self.rows.transform.iter()).find(|t| t.trftype == typ && t.trflang == lang)
    }
    /// CASTSOURCETARGET
    pub fn cast(&self, source: Oid, target: Oid) -> Option<&PgCast> {
        get(&self.rows.cast, &self.cast_key, &(source, target))
    }
    /// CONSTROID
    pub fn constraint(&self, oid: Oid) -> Option<&PgConstraint> {
        get_split(&self.rows.constraint, &self.con_oid, oid)
    }
    /// The constraints on a relation (by `conrelid`).
    pub fn constraints_of(&self, relid: Oid) -> impl Iterator<Item = &PgConstraint> {
        list_split(&self.rows.constraint, &self.con_rel, relid)
    }
    /// `find_inheritance_children`: the direct children of `parent`, by
    /// OID (none unless `relhassubclass`).
    pub fn inheritance_children(&self, parent: Oid) -> Vec<Oid> {
        self.children(parent, self.omit_detached)
    }
    /// [`Self::inheritance_children`] with partitions pending detach,
    /// whatever the snapshot (`omit_detached` false).
    pub fn children_with_detached(&self, parent: Oid) -> Vec<Oid> {
        self.children(parent, false)
    }
    fn children(&self, parent: Oid, omit_detached: bool) -> Vec<Oid> {
        if !self.rel(parent).is_some_and(|r| r.relhassubclass) {
            return Vec::new();
        }
        let mut v: Vec<Oid> = list(&self.rows.inherits, &self.inh_parent, &parent)
            .filter(|i| !(omit_detached && i.inhdetachpending))
            .map(|i| i.inhrelid)
            .collect();
        v.sort_unstable();
        v
    }
    /// The rules of relation `relid` (`RelationBuildRuleLock`), by name.
    /// INDEXRELID
    pub fn index(&self, indexrelid: Oid) -> Option<&PgIndex> {
        get_split(&self.rows.index, &self.ind_oid, indexrelid)
    }

    /// `RelationGetIndexList`: a table's indexes, by OID.
    pub fn indexes_of(&self, relid: Oid) -> impl Iterator<Item = &PgIndex> {
        list_split(&self.rows.index, &self.ind_rel, relid)
    }

    /// Whether some materialized view is not populated (`WITH NO DATA`):
    /// else no statement needs looking for one.
    pub fn has_unpopulated_matview(&self) -> bool {
        *(self.unpopulated).get_or_init(|| {
            (self.rows.class.iter()).any(|r| r.relkind == b'm' && !r.relispopulated)
        })
    }

    /// What `build` derives from this snapshot's rows for relation `relid`,
    /// kept for later statements on this snapshot, one value per type `T`
    /// (relcache.c's entry: `rd_indexlist`, `rd_att`, ... built once).
    /// DDL, ANALYZE and in-place pg_class updates make a new snapshot, which
    /// starts empty: the invalidation. So `build` must read nothing but
    /// this snapshot (no storage, no session state), and `T` must not hold
    /// on to the snapshot (a cycle).
    pub fn rel_derived<T: std::any::Any + Send + Sync>(
        &self,
        relid: Oid,
        build: impl FnOnce() -> Result<T>,
    ) -> Result<std::sync::Arc<T>> {
        self.rel_derived_if(relid, || Ok((build()?, true)))
    }

    /// [`Self::rel_derived`], `build` saying whether its value may be kept
    /// (false: it read more than this snapshot this time).
    pub fn rel_derived_if<T: std::any::Any + Send + Sync>(
        &self,
        relid: Oid,
        build: impl FnOnce() -> Result<(T, bool)>,
    ) -> Result<std::sync::Arc<T>> {
        let key = (relid, std::any::TypeId::of::<T>());
        if let Some(v) = self.derived.get(&key).and_then(|v| v.downcast().ok()) {
            return Ok(v);
        }
        let (v, keep) = build()?;
        let v = std::sync::Arc::new(v);
        if keep {
            self.derived.insert(key, v.clone());
        }
        Ok(v)
    }

    pub fn rules(&self, relid: Oid) -> Vec<&PgRewrite> {
        let mut v: Vec<&PgRewrite> = list(&self.rows.rewrite, &self.rule_rel, &relid).collect();
        v.sort_by(|a, b| a.rulename.cmp(&b.rulename));
        v
    }
    /// The row-level security policies of `relid` (`RelationBuildRowSecurity`,
    /// in `pg_policy_polrelid_polname_index` order).
    pub fn policies(&self, relid: Oid) -> Vec<&PgPolicy> {
        let mut v: Vec<&PgPolicy> = list(&self.rows.policy, &self.pol_rel, &relid).collect();
        v.sort_by(|a, b| a.polname.as_bytes().cmp(b.polname.as_bytes()));
        v
    }
    /// The triggers of relation `relid` (`RelationBuildTriggers`), by name
    /// (the order they fire in).
    pub fn triggers(&self, relid: Oid) -> Vec<&PgTrigger> {
        let mut v: Vec<&PgTrigger> = list(&self.rows.trigger, &self.trig_rel, &relid).collect();
        v.sort_by(|a, b| a.tgname.as_bytes().cmp(b.tgname.as_bytes()));
        v
    }
    pub fn trigger(&self, oid: Oid) -> Option<&PgTrigger> {
        get(&self.rows.trigger, &self.trig_oid, &oid)
    }
    /// STATEXTOID
    pub fn statext(&self, oid: Oid) -> Option<&PgStatisticExt> {
        self.rows.statistic_ext.iter().find(|s| s.oid == oid)
    }
    /// STATEXTNAMENSP
    pub fn statext_by_name(&self, name: &str, nsp: Oid) -> Option<&PgStatisticExt> {
        (self.rows.statistic_ext.iter()).find(|s| s.stxnamespace == nsp && s.stxname == name)
    }
    /// A table's extended statistics objects (`RelationGetStatExtList`
    /// order: by OID).
    pub fn statexts_of(&self, relid: Oid) -> Vec<&PgStatisticExt> {
        let mut v: Vec<&PgStatisticExt> = (self.rows.statistic_ext.iter())
            .filter(|s| s.stxrelid == relid)
            .collect();
        v.sort_by_key(|s| s.oid);
        v
    }
    /// PARTRELID: a partitioned table's partition key.
    pub fn partitioned_table(&self, relid: Oid) -> Option<&PgPartitionedTable> {
        get(&self.rows.partitioned_table, &self.part_rel, &relid)
    }
    /// `get_partition_parent`: a partition's parent.
    pub fn partition_parent(&self, child: Oid) -> Option<Oid> {
        if !self.rel(child).is_some_and(|r| r.relispartition) {
            return None;
        }
        self.inheritance_parents(child).first().copied()
    }
    /// `get_partition_ancestors`: parent, grandparent, ...; a partition
    /// whose detach is pending counts as having no parent (whatever the
    /// snapshot), so the list ends there.
    pub fn partition_ancestors(&self, mut relid: Oid) -> Vec<Oid> {
        let mut out = Vec::new();
        while self.pending_detach(relid).is_none()
            && let Some(p) = self.partition_parent(relid)
        {
            out.push(p);
            relid = p;
        }
        out
    }
    /// The direct parents of `child`, by `inhseqno`. A partition whose
    /// detach is pending still has its parent, whatever the snapshot
    /// (partition.c get_partition_parent(relid, true),
    /// get_partition_ancestors): only the parent's partition list leaves
    /// it out.
    pub fn inheritance_parents(&self, child: Oid) -> Vec<Oid> {
        let mut v: Vec<&PgInherits> = list(&self.rows.inherits, &self.inh_rel, &child).collect();
        v.sort_by_key(|i| i.inhseqno);
        v.into_iter().map(|i| i.inhparent).collect()
    }
    /// Whether a plan made with `self` over relations `rels` is still good
    /// with `now` (plancache.c `PlanCacheRelCallback`: only invalidations
    /// of the relations a plan uses reach it). Changes that leave it good:
    /// pg_class / pg_attribute rows of other relations (their row types
    /// altered, tables created or dropped), composite pg_type rows of
    /// those and types created or dropped. Anything else replans, which
    /// is more often than stock (a new function, say), never less.
    pub fn plan_still_valid(&self, now: &CatalogSnapshot, rels: &[Oid]) -> bool {
        if self.omit_detached != now.omit_detached {
            return false;
        }
        let (a, b) = (&self.rows, &now.rows);
        macro_rules! same {
            ($($f:ident),* $(,)?) => { $(a.$f == b.$f)&&* };
        }
        let rest = same!(
            database,
            authid,
            auth_members,
            namespace,
            proc,
            aggregate,
            operator,
            cast,
            transform,
            attrdef,
            constraint,
            collation,
            conversion,
            am,
            opclass,
            opfamily,
            amop,
            amproc,
            db_role_setting,
            parameter_acl,
            language,
            inherits,
            partitioned_table,
            range,
            enums,
            ts_parser,
            ts_template,
            ts_dict,
            ts_config,
            ts_config_map,
            extension,
            rewrite,
            policy,
            statistic_ext,
            event_trigger,
            default_acl,
            publication,
            publication_rel,
            publication_namespace,
            subscription_rel,
            fdw,
            foreign_server,
            user_mapping,
            foreign_table,
            trigger,
            sqlbody,
            identity_seqs,
        );
        if !rest {
            return false;
        }
        let deps: std::collections::HashSet<Oid> = (rels.iter())
            .flat_map(|&r| self.find_all_inheritors(r))
            .collect();
        // keys whose rows differ (or exist on one side only)
        fn changed<'r, R: PartialEq + 'r, K: Eq + std::hash::Hash + Clone>(
            a: impl IntoIterator<Item = &'r R>,
            b: impl IntoIterator<Item = &'r R>,
            key: impl Fn(&R) -> K,
        ) -> Vec<K> {
            let old: HashMap<K, &R> = a.into_iter().map(|r| (key(r), r)).collect();
            let new: HashMap<K, &R> = b.into_iter().map(|r| (key(r), r)).collect();
            let mut out: Vec<K> = (old.keys())
                .filter(|k| !new.contains_key(*k))
                .cloned()
                .collect();
            out.extend(
                (new.iter())
                    .filter(|(k, r)| old.get(*k) != Some(*r))
                    .map(|(k, _)| k.clone()),
            );
            out
        }
        let class_ok = changed(&a.class, &b.class, |c| c.oid)
            .iter()
            .all(|o| !deps.contains(o));
        let att_key = |c: &PgAttribute| (c.attrelid, c.attnum);
        let att_ok = (changed(&a.attribute.sys, &b.attribute.sys, att_key).iter())
            .chain(&changed(&a.attribute.user, &b.attribute.user, att_key))
            .all(|(r, _)| !deps.contains(r));
        let typ_ok =
            changed(&a.typ, &b.typ, |t| t.oid)
                .iter()
                .all(|o| match (self.typ(*o), now.typ(*o)) {
                    (Some(x), Some(y)) => {
                        x.typrelid != 0 && x.typrelid == y.typrelid && !deps.contains(&x.typrelid)
                    }
                    (Some(t), None) | (None, Some(t)) => !deps.contains(&t.typrelid),
                    (None, None) => true,
                });
        // (a rewrite's new TOAST index, say)
        let index_ok = changed(&a.index, &b.index, |i| i.indexrelid)
            .iter()
            .all(|o| {
                let heap = |c: &CatalogSnapshot| c.index(*o).map(|i| i.indrelid);
                [heap(self), heap(now)]
                    .iter()
                    .flatten()
                    .all(|h| !deps.contains(h))
            });
        class_ok && att_ok && typ_ok && index_ok
    }

    /// `find_all_inheritors`: `parent` and all its descendants,
    /// breadth-first, each once.
    pub fn find_all_inheritors(&self, parent: Oid) -> Vec<Oid> {
        let mut v = vec![parent];
        let mut i = 0;
        while i < v.len() {
            for c in self.inheritance_children(v[i]) {
                if !v.contains(&c) {
                    v.push(c);
                }
            }
            i += 1;
        }
        v
    }
    /// COLLOID
    pub fn collation(&self, oid: Oid) -> Option<&PgCollation> {
        get(&self.rows.collation, &self.coll_oid, &oid)
    }
    /// COLLNAMEENCNSP (`encoding` -1 = usable with any encoding).
    pub fn collation_by_name(&self, name: &str, encoding: i32, nsp: Oid) -> Option<&PgCollation> {
        let key = (name.to_owned(), encoding, nsp);
        get(&self.rows.collation, &self.coll_key, &key)
    }
    /// CONVOID
    pub fn conversion(&self, oid: Oid) -> Option<&PgConversion> {
        self.rows.conversion.iter().find(|c| c.oid == oid)
    }
    /// CONNAMENSP
    // ponytail: linear scan (about 100 rows)
    pub fn conversion_by_name(&self, name: &str, nsp: Oid) -> Option<&PgConversion> {
        (self.rows.conversion.iter()).find(|c| c.conname == name && c.connamespace == nsp)
    }
    /// AMOID
    pub fn am(&self, oid: Oid) -> Option<&PgAm> {
        get(&self.rows.am, &self.am_oid, &oid)
    }
    /// AMNAME
    pub fn am_by_name(&self, name: &str) -> Option<&PgAm> {
        get(&self.rows.am, &self.am_name, name)
    }
    /// The built-in access method whose handler `am` shares (`CREATE ACCESS
    /// METHOD gist2 TYPE INDEX HANDLER gisthandler` makes a `gist`): code
    /// dispatches on the built-in AM's OID, as upstream does on `amhandler`.
    pub fn am_kind(&self, am: Oid) -> Oid {
        let Some(a) = self.am(am).filter(|a| a.oid >= 16384) else {
            return am;
        };
        if self.ext_am.contains_key(&a.amhandler) {
            return EXT_AM_KIND;
        }
        (self.rows.am.iter())
            .find(|b| b.oid < 16384 && b.amhandler == a.amhandler)
            .map_or(am, |b| b.oid)
    }
    /// The extension's index access method `am` is (`GetIndexAmRoutineByAmId`
    /// of an [`EXT_AM_KIND`]).
    pub fn index_am(&self, am: Oid) -> Option<&'static dyn ext::indexam::IndexAm> {
        self.am(am)
            .and_then(|a| self.ext_am.get(&a.amhandler))
            .copied()
    }
    /// [`Self::am_kind`] of a relation's `relam` (0 when the relation is gone).
    pub fn rel_am(&self, relid: Oid) -> Oid {
        self.rel(relid).map_or(0, |r| self.am_kind(r.relam))
    }
    /// CLAOID
    pub fn opclass(&self, oid: Oid) -> Option<&PgOpclass> {
        get(&self.rows.opclass, &self.opc_oid, &oid)
    }
    /// CLAAMNAMENSP
    pub fn opclass_by_name(&self, am: Oid, name: &str, nsp: Oid) -> Option<&PgOpclass> {
        get(
            &self.rows.opclass,
            &self.opc_key,
            &(am, name.to_owned(), nsp),
        )
    }
    /// OPFAMILYOID
    pub fn opfamily(&self, oid: Oid) -> Option<&PgOpfamily> {
        get(&self.rows.opfamily, &self.opf_oid, &oid)
    }
    /// OPFAMILYAMNAMENSP
    pub fn opfamily_by_name(&self, am: Oid, name: &str, nsp: Oid) -> Option<&PgOpfamily> {
        get(
            &self.rows.opfamily,
            &self.opf_key,
            &(am, name.to_owned(), nsp),
        )
    }
    /// AMOPSTRATEGY
    pub fn amop(&self, family: Oid, left: Oid, right: Oid, strategy: i16) -> Option<&PgAmop> {
        let key = (family, left, right, strategy);
        get(&self.rows.amop, &self.amop_strategy, &key)
    }
    /// AMOPOPID list by operator: every opfamily membership of `opr`.
    pub fn amops_of(&self, opr: Oid) -> impl Iterator<Item = &PgAmop> {
        list(&self.rows.amop, &self.amop_opr, &opr)
    }
    /// AMPROCNUM
    pub fn amproc(&self, family: Oid, left: Oid, right: Oid, num: i16) -> Option<&PgAmproc> {
        let key = (family, left, right, num);
        get(&self.rows.amproc, &self.amproc_num, &key)
    }

    // --- built-in function registry ---

    /// The Rust implementation of an internal-language function.
    pub fn builtin(&self, proc: Oid) -> Option<Builtin> {
        self.builtins.get(&proc).copied()
    }

    /// A strict function on the extension API ([`ext::Function::Strict`]),
    /// called with its arguments converted.
    pub fn ext_strict(&self, proc: Oid) -> Option<Support> {
        self.ext_strict.get(&proc).cloned()
    }

    /// [`CatalogSnapshot::builtin`] or [`CatalogSnapshot::ext_strict`].
    pub fn support(&self, proc: Oid) -> Option<Support> {
        // text hashes of the bytes stored (P1-350a, types::encoded_hash)
        let enc = self.encoding();
        if types::mb::stored_differently(enc)
            && let Some(s) = self
                .proc(proc)
                .and_then(|p| types::encoded_hash(&p.prosrc, enc))
        {
            return Some(s);
        }
        (self.builtin(proc).map(Support::from)).or_else(|| self.ext_strict(proc))
    }

    /// Symbol `symbol` of the extension library `probin` names, for this
    /// database.
    pub fn ext_function(&self, probin: &str, symbol: &str) -> Option<ext::Function> {
        (self.rows.libraries).lookup(self.ext_database(), probin, symbol)
    }

    /// The database as the extension API's registries see it.
    pub fn ext_database(&self) -> ext::Database {
        ext::Database {
            case_mode: ext::host::case_mode(self.case_mode(100)),
            libc_collate: self.libc_collate(100).is_some(),
        }
    }

    /// Whether collation `coll` (the database's for the default collation)
    /// uses the ICU provider.
    pub fn is_icu_collation(&self, coll: Oid) -> bool {
        if coll == 100 {
            return self
                .database(self.db.oid)
                .is_some_and(|d| d.datlocprovider == b'i');
        }
        self.collation(coll).is_some_and(|c| c.collprovider == b'i')
    }

    /// `GetDatabaseEncodingName()`: the encoding text of this database is
    /// stored in (P1-346b, `storage::dbenc`).
    pub fn encoding(&self) -> &'static str {
        self.database(self.db.oid)
            .map_or("UTF8", |d| types::mb::encoding_name(d.encoding))
    }

    /// The case mapping of collation `coll`'s ctype (the database's for the
    /// default collation), as `pg_newlocale_from_collation` picks it: C/POSIX
    /// ctype ASCII only, libc UTF-8 `towlower`, builtin and ICU Unicode.
    pub fn case_mode(&self, coll: Oid) -> types::CaseMode {
        if coll == 100 {
            return self
                .database(self.db.oid)
                .map_or(types::CaseMode::C, db_case_mode);
        }
        let Some(c) = self.collation(coll) else {
            return types::CaseMode::C;
        };
        match c.collprovider {
            b'i' => types::CaseMode::Full,
            b'b' => types::CaseMode::builtin(c.colllocale.as_deref()),
            b'c' => types::CaseMode::libc(c.collctype.as_deref().unwrap_or("C")),
            _ => types::CaseMode::C,
        }
    }

    /// The ICU locale, rules and deterministic flag of collation `coll` (the
    /// database's for the default collation); `None` unless ICU.
    pub fn icu_locale(&self, coll: Oid) -> Option<(String, Option<String>, bool)> {
        let (loc, rules, det) = if coll == 100 {
            let d = self
                .database(self.db.oid)
                .filter(|d| d.datlocprovider == b'i')?;
            (d.datlocale.clone(), d.daticurules.clone(), true)
        } else {
            let c = self.collation(coll).filter(|c| c.collprovider == b'i')?;
            (
                c.colllocale.clone(),
                c.collicurules.clone(),
                c.collisdeterministic,
            )
        };
        Some((loc.unwrap_or_default(), rules, det))
    }

    /// The ICU collator of collation `coll` (the database's for the default
    /// collation) and whether it is deterministic; `None` unless ICU.
    pub fn icu_collator(&self, coll: Oid) -> Option<(std::sync::Arc<uca::Collator>, bool)> {
        let (loc, rules, det) = self.icu_locale(coll)?;
        // CREATE COLLATION checked that it opens
        let c = match rules {
            Some(r) => uca::Collator::with_rules(&loc, &r),
            None => uca::Collator::open(&loc),
        };
        Some((std::sync::Arc::new(c.unwrap_or_default()), det))
    }

    /// The string comparison `proc` as it runs under collation `coll` when
    /// that is an ICU collation (`types::icu_builtin`); `None` when `proc`
    /// runs as [`builtin`](Self::builtin) says.
    pub fn collated_builtin(&self, proc: Oid, coll: Oid) -> Option<types::Support> {
        if coll == 0 {
            return None;
        }
        let p = self.proc(proc)?;
        let Some((c, det)) = self.icu_collator(coll) else {
            if self.libc_collate(coll).is_some() {
                return types::libc_builtin(&p.prosrc);
            }
            // bytewise, in the encoding text is stored in (UTF8 and LATIN1
            // order like their code points)
            let enc = self.encoding();
            return (types::mb::stored_differently(enc) && enc != "LATIN1")
                .then(|| types::encoded_builtin(&p.prosrc, enc))
                .flatten();
        };
        types::icu_builtin(&p.prosrc, c, det)
    }

    /// The LC_COLLATE of collation `coll` (the database's for the default
    /// collation) when it is a libc collation we have `strcoll` tables for.
    pub fn libc_collate(&self, coll: Oid) -> Option<String> {
        let name = if coll == 100 {
            let d = self.database(self.db.oid)?;
            (d.datlocprovider == b'c').then(|| d.datcollate.clone())?
        } else {
            let c = self.collation(coll).filter(|c| c.collprovider == b'c')?;
            c.collcollate.clone()?
        };
        types::libc_collate::has_collate(&name).then_some(name)
    }

    /// A type's I/O functions, if `types::type_io` implements the
    /// `typinput`/`typoutput`/`typreceive`/`typsend` it uses.
    pub fn type_io(&self, typ: Oid) -> Option<TypeIo> {
        self.type_io.get(&self.base_type(typ)).copied()
    }

    /// Internal-language functions with no Rust implementation yet (neither
    /// a [`builtin`](Self::builtin) nor part of a [`type_io`](Self::type_io)).
    pub fn unimplemented_builtins(&self) -> impl Iterator<Item = &PgProc> {
        self.rows.proc.iter().filter(|p| {
            p.prolang == INTERNAL_LANGUAGE_ID
                && !self.builtins.contains_key(&p.oid)
                && !self.io_procs.contains_key(&p.oid)
        })
    }

    // --- type helpers (lsyscache.c, parse_coerce.c, indexcmds.c) ---

    /// `getBaseType`: follow domains down to their base type.
    pub fn base_type(&self, mut typ: Oid) -> Oid {
        while let Some(t) = self.typ(typ).filter(|t| t.typtype == b'd') {
            typ = t.typbasetype;
        }
        typ
    }

    /// `getBaseTypeAndTypmod`: the base type, and the domain's typmod when
    /// `typmod` is -1.
    pub fn base_type_and_typmod(&self, mut typ: Oid, mut typmod: i32) -> (Oid, i32) {
        while let Some(t) = self.typ(typ).filter(|t| t.typtype == b'd') {
            typ = t.typbasetype;
            if typmod == -1 {
                typmod = t.typtypmod;
            }
        }
        (typ, typmod)
    }

    /// `get_element_type`: the element type of a true array type, else 0.
    pub fn element_type(&self, typ: Oid) -> Oid {
        const F_ARRAY_SUBSCRIPT_HANDLER: Oid = 6179;
        match self.typ(typ) {
            Some(t) if t.typelem != 0 && t.typsubscript == F_ARRAY_SUBSCRIPT_HANDLER => t.typelem,
            _ => 0,
        }
    }

    /// `IsBinaryCoercible` (parse_coerce.c `IsBinaryCoercibleWithCast`).
    pub fn is_binary_coercible(&self, src: Oid, target: Oid) -> bool {
        use pseudo::*;
        if src == target || matches!(target, ANY | ANYELEMENT | ANYCOMPATIBLE) {
            return true;
        }
        let src = if src != 0 { self.base_type(src) } else { src };
        if src == target {
            return true;
        }
        let typtype = self.typ(src).map_or(0, |t| t.typtype);
        let is_array = self.element_type(src) != 0;
        let complex = |t: Oid| {
            self.typ(self.base_type(t))
                .is_some_and(|t| t.typtype == b'c')
        };
        let ok = match target {
            ANYARRAY | ANYCOMPATIBLEARRAY => is_array,
            ANYNONARRAY | ANYCOMPATIBLENONARRAY => !is_array,
            ANYENUM => typtype == b'e',
            ANYRANGE | ANYCOMPATIBLERANGE => typtype == b'r',
            ANYMULTIRANGE | ANYCOMPATIBLEMULTIRANGE => typtype == b'm',
            RECORD => complex(src),
            RECORDARRAY => is_array && complex(self.element_type(src)),
            _ => false,
        };
        ok || self
            .cast(src, target)
            .is_some_and(|c| c.castmethod == b'b' && c.castcontext == b'i')
    }

    /// `GetDefaultOpClass` (indexcmds.c): the default operator class of
    /// access method `am` for `typ`: an exact match, else the one
    /// binary-coercible match (a preferred type breaks ties, for varchar).
    pub fn default_opclass(&self, typ: Oid, am: Oid) -> Result<Option<Oid>> {
        let typ = self.base_type(typ);
        let category = self.typ(typ).map_or(0, |t| t.typcategory);
        let preferred = |t: Oid| {
            self.typ(t)
                .is_some_and(|t| t.typcategory == category && t.typispreferred)
        };
        let mut result = None;
        let (mut nexact, mut ncompatible, mut ncompatiblepreferred) = (0, 0, 0);
        for o in self
            .rows
            .opclass
            .iter()
            .filter(|o| o.opcmethod == am && o.opcdefault)
        {
            if o.opcintype == typ {
                nexact += 1;
                result = Some(o.oid);
            } else if nexact == 0 && self.is_binary_coercible(typ, o.opcintype) {
                if preferred(o.opcintype) {
                    ncompatiblepreferred += 1;
                    result = Some(o.oid);
                } else if ncompatiblepreferred == 0 {
                    ncompatible += 1;
                    result = Some(o.oid);
                }
            }
        }
        if nexact > 1 {
            let name = self.typ(typ).map_or(String::new(), |t| t.typname.clone());
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "there are multiple default operator classes for data type %s", name
            ));
        }
        let unique = nexact == 1
            || ncompatiblepreferred == 1
            || (ncompatiblepreferred == 0 && ncompatible == 1);
        Ok(result.filter(|_| unique))
    }
}

/// Pseudo-type OIDs (pg_type.dat).
pub mod pseudo {
    use storage::Oid;
    pub const RECORD: Oid = 2249;
    pub const RECORDARRAY: Oid = 2287;
    pub const ANY: Oid = 2276;
    pub const ANYARRAY: Oid = 2277;
    pub const ANYELEMENT: Oid = 2283;
    pub const ANYNONARRAY: Oid = 2776;
    pub const ANYENUM: Oid = 3500;
    pub const ANYRANGE: Oid = 3831;
    pub const ANYMULTIRANGE: Oid = 4537;
    pub const ANYCOMPATIBLEMULTIRANGE: Oid = 4538;
    pub const ANYCOMPATIBLE: Oid = 5077;
    pub const ANYCOMPATIBLEARRAY: Oid = 5078;
    pub const ANYCOMPATIBLENONARRAY: Oid = 5079;
    pub const ANYCOMPATIBLERANGE: Oid = 5080;
}

fn get<'a, R, K, Q>(rows: &'a [R], ix: &Ix<K>, key: &Q) -> Option<&'a R>
where
    K: Hash + Eq + std::borrow::Borrow<Q>,
    Q: Hash + Eq + ?Sized,
{
    ix.get(key).map(|&i| &rows[i])
}

fn list<'a, R, K, Q>(
    rows: &'a [R],
    ix: &'a Multi<K>,
    key: &Q,
) -> impl Iterator<Item = &'a R> + use<'a, R, K, Q>
where
    K: Hash + Eq + std::borrow::Borrow<Q>,
    Q: Hash + Eq + ?Sized,
{
    ix.get(key).into_iter().flatten().map(|&i| &rows[i])
}

fn lookup_failed(relid: Oid) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "cache lookup failed for relation %u", relid
    )
}
