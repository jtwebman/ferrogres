//! The few cumulative-statistics functions that need no counters
//! (src/backend/utils/adt/pgstatfuncs.c). There is no statistics subsystem
//! yet, so there is never a stats snapshot and nothing to flush.

use super::funcs::Native;
use errors::{error, sqlstate};
use types::Datum;

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    Some(match prosrc {
        // pgstat_force_next_flush: nothing is pending
        "pg_stat_force_next_flush" => Scalar(|_, _| Ok(Some(Datum::ByVal(0)))),
        // no snapshot taken: NULL
        "pg_stat_get_snapshot_timestamp" => Scalar(|_, _| Ok(None)),
        // pg_notify (async.c): the same checks as NOTIFY
        "pg_notify" => Scalar(|cx, a| {
            let env = cx.io.env.ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                )
            })?;
            let t = |i: usize| {
                a.get(i)
                    .and_then(|d| d.as_ref())
                    .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
                    .unwrap_or_default()
            };
            let (c, p) = (t(0), t(1));
            if c.is_empty() {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "channel name cannot be empty"
                ));
            }
            if c.len() >= 64 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "channel name too long"
                ));
            }
            if p.len() >= 7999 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "payload string too long"
                ));
            }
            crate::notify::queue(env.session, &c, &p);
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_listening_channels" => Set(|cx, _| {
            let env = cx.io.env.ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                )
            })?;
            let rows: Vec<_> = env
                .session
                .listen
                .borrow()
                .iter()
                .map(|c| Ok(vec![Some(Datum::from_bytes(c.as_bytes()))]))
                .collect();
            Ok(Box::new(rows.into_iter()))
        }),
        // the queue is never more than a few entries long
        "pg_notification_queue_usage" => Scalar(|_, _| Ok(Some(Datum::from_f64(0.0)))),
        _ => return None,
    })
}
