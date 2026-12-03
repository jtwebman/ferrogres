//! The few cumulative-statistics functions that need no counters
//! (src/backend/utils/adt/pgstatfuncs.c). There is no statistics subsystem
//! yet, so there is never a stats snapshot and nothing to flush.

use super::funcs::Native;
use types::Datum;

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        // pgstat_force_next_flush: nothing is pending
        "pg_stat_force_next_flush" => Scalar(|_, _| Ok(Some(Datum::ByVal(0)))),
        // no snapshot taken: NULL
        "pg_stat_get_snapshot_timestamp" => Scalar(|_, _| Ok(None)),
        _ => return None,
    })
}
