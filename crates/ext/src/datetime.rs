//! Date/time values (btree_gin, btree_gist): their limits and the
//! cross-type conversions the btree opclasses need, upstream's
//! (`utils/adt/date.c`, `timestamp.c`).

/// The session's date/time settings (TimeZone, DateStyle, ...).
#[derive(Clone, Debug, Default)]
pub struct Config(pub(crate) types::DateTimeConfig);
