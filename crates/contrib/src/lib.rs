//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod amcheck;
mod auth_delay;
mod auto_explain;
mod basic_archive;
mod bloom;
mod btree_gin;
mod btree_gist;
mod citext;
mod cube;
mod daitch_mokotoff;
mod daitch_mokotoff_tables;
mod dblink;
mod dict_int;
mod dict_xsyn;
mod dmetaphone;
#[cfg(any(test, feature = "testpl"))]
mod dummy_seclabel;
mod earthdistance;
mod file_fdw;
mod fuzzystrmatch;
mod hstore;
#[cfg(any(test, feature = "testpl"))]
mod injection_points;
mod inspect;
mod intarray;
mod isn;
mod isn_tables;
mod lo;
mod ltree;
#[cfg(any(test, feature = "testpl"))]
mod oauth_validator;
mod pageinspect;
mod passwordcheck;
mod pg_buffercache;
mod pg_freespacemap;
mod pg_logicalinspect;
mod pg_overexplain;
mod pg_plan_advice;
mod pg_prewarm;
mod pg_stash_advice;
mod pg_stat_statements;
mod pg_surgery;
mod pg_trgm;
mod pg_visibility;
mod pg_walinspect;
mod pgcrypto;
mod pgoutput;
mod pgrowlocks;
mod pgstattuple;
mod postgres_fdw;
#[cfg(any(test, feature = "testpl"))]
mod regress;
mod seg;
mod spi;
mod sslinfo;
mod tablefunc;
mod tcn;
#[cfg(any(test, feature = "testpl"))]
mod test_aio;
#[cfg(any(test, feature = "testpl"))]
mod test_custom_stats;
mod test_decoding;
#[cfg(any(test, feature = "testpl"))]
mod test_planner;
#[cfg(any(test, feature = "testpl"))]
mod test_shmem;
#[cfg(any(test, feature = "testpl"))]
mod test_slru;
#[cfg(any(test, feature = "testpl"))]
mod test_wait_lsn;
#[cfg(any(test, feature = "testpl"))]
mod testpl;
mod tsm_system;
mod unaccent;
mod uuid_ossp;
mod xml2;

/// The libraries on the extension API ([`ext`]); the server links them in
/// (its `contrib` feature).
pub const LIBRARIES: &[ext::Library] = &[
    amcheck::LIBRARY,
    auth_delay::LIBRARY,
    auto_explain::LIBRARY,
    basic_archive::LIBRARY,
    bloom::LIBRARY,
    btree_gin::LIBRARY,
    btree_gist::LIBRARY,
    citext::LIBRARY,
    cube::LIBRARY,
    dblink::LIBRARY,
    dict_int::LIBRARY,
    dict_xsyn::LIBRARY,
    earthdistance::LIBRARY,
    file_fdw::LIBRARY,
    fuzzystrmatch::LIBRARY,
    hstore::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    injection_points::LIBRARY,
    intarray::LIBRARY,
    isn::LIBRARY,
    ltree::LIBRARY,
    pageinspect::LIBRARY,
    passwordcheck::LIBRARY,
    pg_buffercache::LIBRARY,
    pg_freespacemap::LIBRARY,
    pg_logicalinspect::LIBRARY,
    pg_overexplain::LIBRARY,
    pg_plan_advice::LIBRARY,
    pg_prewarm::LIBRARY,
    pg_stat_statements::LIBRARY,
    pg_stash_advice::LIBRARY,
    pg_surgery::LIBRARY,
    pg_trgm::LIBRARY,
    pg_visibility::LIBRARY,
    pg_walinspect::LIBRARY,
    pgcrypto::LIBRARY,
    pgrowlocks::LIBRARY,
    pgstattuple::LIBRARY,
    postgres_fdw::LIBRARY,
    seg::LIBRARY,
    sslinfo::LIBRARY,
    spi::AUTOINC,
    spi::INSERT_USERNAME,
    spi::MODDATETIME,
    spi::REFINT,
    lo::LIBRARY,
    tablefunc::LIBRARY,
    tcn::LIBRARY,
    pgoutput::LIBRARY,
    test_decoding::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    oauth_validator::VALIDATOR,
    #[cfg(any(test, feature = "testpl"))]
    oauth_validator::FAIL_VALIDATOR,
    #[cfg(any(test, feature = "testpl"))]
    oauth_validator::MAGIC_VALIDATOR,
    #[cfg(any(test, feature = "testpl"))]
    regress::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    dummy_seclabel::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    test_aio::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    test_custom_stats::FIXED_LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    test_custom_stats::VAR_LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    test_planner::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    test_shmem::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    test_slru::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    test_wait_lsn::LIBRARY,
    #[cfg(any(test, feature = "testpl"))]
    testpl::LIBRARY,
    tsm_system::ROWS,
    tsm_system::TIME,
    unaccent::LIBRARY,
    uuid_ossp::LIBRARY,
    xml2::LIBRARY,
];

/// The symbol of a function only the server calls (a template's lexize).
pub(crate) fn template_stub(_: &[ext::Datum]) -> ext::Result<ext::Datum> {
    Err(ext::error!(
        ext::sqlstate::FEATURE_NOT_SUPPORTED,
        "this function can only be called by the server"
    ))
}
