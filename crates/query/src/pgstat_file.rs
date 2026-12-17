//! `pg_stat/pgstat.stat`: the statistics written at a clean shutdown and
//! read (then removed) at startup (pgstat.c `pgstat_write_statsfile`,
//! `pgstat_read_statsfile`, `pgstat_restore_stats`). The format is our
//! own (magic, version, every entry of [`Store`]); stock reading it logs
//! "corrupted statistics file" and starts empty, as we do for its file.
//!
//! After an unclean shutdown (pg_control not shut down) the file is removed
//! unread (`pgstat_discard_stats`).

use crate::pgstat::*;
use errors::{PgError, report, sqlstate};
use std::collections::HashMap;
use std::hash::Hash;
use std::io::Write;
use std::path::Path;

/// Not stock's `PGSTAT_FILE_FORMAT_ID`, so stock rejects our file.
const MAGIC: u32 = 0x4652_5354;
const VERSION: u32 = 10;
const END: u32 = 0x454e_4421;

trait Ser: Sized {
    fn put(&self, o: &mut Vec<u8>);
    fn get(r: &mut &[u8]) -> Option<Self>;
}

impl Ser for i64 {
    fn put(&self, o: &mut Vec<u8>) {
        o.extend(self.to_le_bytes());
    }
    fn get(r: &mut &[u8]) -> Option<i64> {
        let (a, b) = r.split_at_checked(8)?;
        *r = b;
        Some(i64::from_le_bytes(a.try_into().ok()?))
    }
}
impl Ser for u32 {
    fn put(&self, o: &mut Vec<u8>) {
        o.extend(self.to_le_bytes());
    }
    fn get(r: &mut &[u8]) -> Option<u32> {
        let (a, b) = r.split_at_checked(4)?;
        *r = b;
        Some(u32::from_le_bytes(a.try_into().ok()?))
    }
}
impl Ser for Vec<u8> {
    fn put(&self, o: &mut Vec<u8>) {
        (self.len() as i64).put(o);
        o.extend(self);
    }
    fn get(r: &mut &[u8]) -> Option<Self> {
        let n = usize::try_from(i64::get(r)?).ok()?;
        let (a, b) = r.split_at_checked(n)?;
        *r = b;
        Some(a.to_vec())
    }
}
impl Ser for String {
    fn put(&self, o: &mut Vec<u8>) {
        (self.len() as i64).put(o);
        o.extend(self.as_bytes());
    }
    fn get(r: &mut &[u8]) -> Option<String> {
        let n = usize::try_from(i64::get(r)?).ok()?;
        let (a, b) = r.split_at_checked(n)?;
        *r = b;
        String::from_utf8(a.to_vec()).ok()
    }
}
impl<A: Ser, B: Ser> Ser for (A, B) {
    fn put(&self, o: &mut Vec<u8>) {
        self.0.put(o);
        self.1.put(o);
    }
    fn get(r: &mut &[u8]) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?))
    }
}
impl<T: Ser, const N: usize> Ser for [T; N] {
    fn put(&self, o: &mut Vec<u8>) {
        self.iter().for_each(|x| x.put(o));
    }
    fn get(r: &mut &[u8]) -> Option<Self> {
        let v = (0..N).map(|_| T::get(r)).collect::<Option<Vec<T>>>()?;
        v.try_into().ok()
    }
}
impl<K: Ser + Eq + Hash, V: Ser> Ser for HashMap<K, V> {
    fn put(&self, o: &mut Vec<u8>) {
        (self.len() as i64).put(o);
        for (k, v) in self {
            k.put(o);
            v.put(o);
        }
    }
    fn get(r: &mut &[u8]) -> Option<Self> {
        let n = usize::try_from(i64::get(r)?).ok()?;
        let mut m = HashMap::new();
        for _ in 0..n {
            m.insert(K::get(r)?, V::get(r)?);
        }
        Some(m)
    }
}

/// Field-by-field `Ser` for a struct whose fields are all `Ser`.
macro_rules! ser {
    ($($t:ty { $($f:ident),* $(,)? })*) => {$(
        impl Ser for $t {
            fn put(&self, o: &mut Vec<u8>) { $(self.$f.put(o);)* }
            fn get(r: &mut &[u8]) -> Option<Self> {
                Some(Self { $($f: Ser::get(r)?),* })
            }
        }
    )*};
}

ser! {
    TabEntry { numscans, lastscan, tuples_returned, tuples_fetched, tuples_inserted,
        tuples_updated, tuples_deleted, tuples_hot_updated, tuples_newpage_updated,
        live_tuples, dead_tuples, mod_since_analyze, ins_since_vacuum, blocks_fetched,
        blocks_hit, last_vacuum_time, vacuum_count, last_autovacuum_time,
        autovacuum_count, last_analyze_time, analyze_count, last_autoanalyze_time,
        autoanalyze_count, total_vacuum_time, total_autovacuum_time, total_analyze_time,
        total_autoanalyze_time, stat_reset_time }
    FuncEntry { calls, total_time, self_time, stat_reset_time }
    SubEntry { counts, reset }
    DbEntry { xact_commit, xact_rollback, blocks_fetched, blocks_hit, tuples_returned,
        tuples_fetched, tuples_inserted, tuples_updated, tuples_deleted, sessions,
        temp_files, temp_bytes, parallel_workers_to_launch, parallel_workers_launched,
        conflicts, checksum_failures, checksum_last_failure, stat_reset_time }
    storage::logical::Stats { spill_txns, spill_count, spill_bytes, mem_exceeded_count,
        total_txns, total_bytes, stream_txns, stream_count, stream_bytes, slotsync_skip_count,
        slotsync_last_skip }
    IoView { hits, reads, extends, writes, fsyncs, evictions, evict_writes, wal_writes,
        wal_fsyncs, wal_records, wal_bytes, wal_fpi, wal_fpi_bytes, wal_sender_reads, wal_receiver_writes, local, ctx, fastpath_exceeded }
    Archiver { archived_count, last_archived_wal, last_archived_time, failed_count,
        last_failed_wal, last_failed_time }
    Fixed { reset, slru_reset, slru_zeroed, ckpt_timed, ckpt_requested, ckpt_performed,
        ckpt_buffers_written, archiver, hits, reads, io_base, wal_base, lock_base }
    Store { tabs, funcs, dbs, subs, slots, fixed, custom, custom_reset }
}

fn path(dir: &Path) -> std::path::PathBuf {
    dir.join("pg_stat/pgstat.stat")
}

fn io_log(msg: &'static str, p: &Path, e: &std::io::Error) -> PgError {
    let (_, m) = storage::smgr::file_error(e);
    PgError::new(
        errors::Severity::Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        msg,
        vec![p.display().to_string().into(), m.into()],
    )
}

fn encode(s: &Store) -> Vec<u8> {
    let mut o = Vec::new();
    MAGIC.put(&mut o);
    VERSION.put(&mut o);
    s.put(&mut o);
    END.put(&mut o);
    o
}

impl StatsHub {
    /// `pgstat_write_statsfile` at a clean shutdown, once the shutdown
    /// checkpoint is done. The I/O, WAL and lock bases are rebased onto
    /// the counts a restarted cluster begins from (zero).
    pub fn write_file(&self, dir: &Path, cluster: &storage::Cluster) -> Result<(), PgError> {
        let mut s = self.store().clone();
        let cur = IoView::of(cluster, 0, 0);
        let f = &mut s.fixed;
        f.io_base = f.io_base.since(&cur);
        f.wal_base = f.wal_base.since(&cur);
        f.lock_base = f.lock_base.since(&cur);
        let o = encode(&s);
        let (p, tmp) = (path(dir), dir.join("pg_stat/pgstat.tmp"));
        let w = (|| {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&o)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &p)
        })();
        w.map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io_log(
                "could not write temporary statistics file \"%s\": %m",
                &tmp,
                &e,
            )
        })
    }

    /// `pgstat_restore_stats`: read the file and remove it. A missing file
    /// is silent; an unreadable one is logged and ignored. Entries of
    /// replication slots that no longer exist are dropped.
    pub fn read_file(
        &self,
        dir: &Path,
        crashed: bool,
        slot_exists: impl Fn(&str) -> bool,
    ) -> Option<PgError> {
        let p = path(dir);
        let data = match std::fs::read(&p) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if crashed {
                    self.store().custom_reset = now();
                }
                return None;
            }
            Err(e) => return Some(io_log("could not open statistics file \"%s\": %m", &p, &e)),
        };
        let _ = std::fs::remove_file(&p);
        if crashed {
            self.store().custom_reset = now();
            return None; // pgstat_discard_stats
        }
        let parse = |mut r: &[u8]| {
            let r = &mut r;
            (u32::get(r)? == MAGIC && u32::get(r)? == VERSION).then_some(())?;
            let s = Store::get(r)?;
            (u32::get(r)? == END && r.is_empty()).then_some(s)
        };
        match parse(&data) {
            Some(mut s) => {
                s.slots.retain(|n, _| slot_exists(n));
                *self.store() = s;
                None
            }
            None => Some(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "corrupted statistics file \"%s\"",
                p.display().to_string()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_foreign_file() {
        let d = std::env::temp_dir().join(format!("pgstat-{}", std::process::id()));
        std::fs::create_dir_all(d.join("pg_stat")).unwrap();
        let hub = StatsHub::default();
        hub.store().tabs.insert(
            (1, 2),
            TabEntry {
                dead_tuples: 7,
                ..Default::default()
            },
        );
        hub.store()
            .slots
            .insert("a".into(), (Default::default(), 5));
        hub.store()
            .slots
            .insert("gone".into(), (Default::default(), 5));
        std::fs::write(path(&d), encode(&hub.store())).unwrap();
        let h2 = StatsHub::default();
        assert!(h2.read_file(&d, false, |n| n == "a").is_none());
        assert_eq!(h2.store().tabs[&(1, 2)].dead_tuples, 7);
        assert_eq!(h2.store().slots.len(), 1);
        assert!(!path(&d).exists());
        std::fs::write(path(&d), [1, 2, 3]).unwrap();
        assert!(StatsHub::default().read_file(&d, false, |_| true).is_some());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
